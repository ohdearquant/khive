# API Reference

khive exposes exactly one MCP tool, `request`. Every public verb from the production
packs is dispatched through that single tool via a small request DSL.
This page documents the DSL grammar, the response envelope, and every verb's full
parameter contract, so an agent can call khive correctly without reading Rust source.

The live registry is authoritative: run `request(ops="verbs()")` against your server to
discover its loaded pack set and total. The static sections below are audited against pack
`HandlerDef`/`ParamDef` declarations; the kg catalog was refreshed against the 20-entry
`KG_HANDLERS` table and its integration contract when `db_diagnostics` shipped.

An always-machine-readable copy of this page is at
[`/md/api-reference.md`](md/api-reference.md). The site also publishes
[`/llms.txt`](llms.txt) (a short index) and [`/llms-full.txt`](llms-full.txt)
(every guide page concatenated) for agents that prefer one fetch over several.

## Packs at a glance

| Pack        | Verbs | Load with                                  | Optional?           |
| ----------- | ----- | ------------------------------------------ | ------------------- |
| `kg`        | 31    | `KHIVE_PACKS=kg`                           | No — base substrate |
| `gtd`       | 9     | `KHIVE_PACKS=kg,gtd`                       | Yes                 |
| `memory`    | 7     | `KHIVE_PACKS=kg,memory`                    | Yes                 |
| `brain`     | 17    | `KHIVE_PACKS=kg,brain`                     | Yes                 |
| `comm`      | 20    | `KHIVE_PACKS=kg,comm`                      | Yes                 |
| `schedule`  | 4     | `KHIVE_PACKS=kg,schedule`                  | Yes                 |
| `knowledge` | 21    | `KHIVE_PACKS=kg,knowledge`                 | Yes                 |
| `session`   | 7     | `KHIVE_PACKS=kg,session`                   | Yes                 |
| `git`       | 40    | `KHIVE_PACKS=kg,git`                       | Yes                 |
| `code`      | 7     | `KHIVE_PACKS=kg,code`                      | Yes                 |
| `workspace` | 0     | `KHIVE_PACKS=kg,git,gtd,session,workspace` | Yes                 |
| `blob`      | 9     | `KHIVE_PACKS=kg,blob`                      | Yes                 |
| `tool`      | 19    | `KHIVE_PACKS=kg,tool`                      | Yes                 |
| `exec`      | 9     | `KHIVE_PACKS=kg,exec`                      | Yes                 |

`git` also registers the `commit` / `issue` / `pull_request` note kinds and the shared
`run_ingest` core (`crates/khive-pack-git/src/ingest.rs`) that both `git.digest` and the
`kkernel git-ingest` CLI drive. Its 40 verbs are `git.digest` (read/ingest), `git.ingest_cursor` (a read of the
stored ingest cursor and checkpoint for one project and source kind), the four
write verbs `git.commit` / `git.branch` / `git.update_ref` / `git.push` (ADR-108) that shell to system git
with hardened, allowlisted argv construction, the four read verbs `git.status` /
`git.log` / `git.is_ancestor` / `git.init`, and the dev-loop verbs `git.checkout` /
`git.diff` / `git.gates` / `git.receipts` / `git.reconcile` / `git.pr_open` / `git.pr_review` /
`git.pr_merge` / `git.pr_state` / `git.pr_list` / `git.issue` / `git.issue_list` / `git.issue_open` / `git.issue_comment` / `git.issue_close` / `git.fetch` / `git.pr_edit` / `git.pr_close` / `git.pr_comment` / `git.check_cancel` / `git.check_rerun` /
`git.pr_ready` / `git.pr_update_branch` / `git.merge` / `git.check_log` / `git.check_runs` /
`git.runs` / `git.run_jobs` / `git.job_log` / `git.branch_delete` (ADR-182). Initial remote cache setup failures and terminal refetch/reclone
cache failures in `git.digest` return `RemoteFetchError` in-process. On the MCP `request`
wire, the failed `tool: "git.digest"` result carries
`error: {kind: "remote_fetch_error", remote, message, domain_disposition}`. `remote`
is the digest source URL without userinfo, query, or fragment; `message` names the failed
setup/recovery stage and includes available bounded, sanitized git diagnostics, or the
non-git I/O, size-cap, or ownership-refusal text. It is not a git-write policy-table or
receipt error (ADR-088 Amendment 1, Remote-URL mode, point 5). A successful repair earns
one more snapshot attempt; a snapshot still failing after the bounded repairs remains
`InvalidInput`. A source that parses as neither a local path nor a remote URL also remains
`InvalidInput`. An error does not imply rollback of earlier ingest work.

`workspace` requires `kg`, `git`, `gtd`, and `session` to be loaded alongside it (the runtime rejects a pack set that omits a declared dependency), so its minimal example lists all four.

`schedule` requires `kg`. `schedule.remind` additionally requires `comm.send` at
creation time and persists nothing when that delivery capability is absent; the other
three schedule verbs remain available without `comm`.

`code` registers the `finding` note kind and edge rules, `code.ingest` (source ingest,
ADR-085), and `code.list`, `code.search`, `code.deps` (registered-map reads, ADR-139); its
`findings.json` batch ingest still runs only through the `kkernel code-ingest` admin CLI
path, not the MCP verb surface.
That admin path is history-preserving: a deterministic entity, finding-note,
or annotation-edge ID is skipped even when its row is soft-deleted, so neither
real re-ingest nor `--dry-run` treats a tombstone as a new record or resurrects
it.

`blob` registers no note or entity kinds; its nine verbs (`blob.put` / `blob.get` /
`blob.stat` / `blob.begin` / `blob.put_part` / `blob.commit` / `blob.abort` /
`blob.import` / `blob.export`) expose content-addressed storage, sequential uploads
and server file transfers (ADR-111, ADR-173). A normal file-backed boot installs a
default `FsBlobStore` rooted beside the database file even with no `[storage.blob]`
section and no `KHIVE_BLOB_ROOT` set; the storage and upload verbs only stay
unconfigured (erroring until a backend is installed) when the server boots against an
in-memory backend, which has no directory to default a root beside. Staged uploads currently
use the filesystem backend; the S3 backend retains `blob.put` / `blob.get` / `blob.stat`
and refuses creation of new staging with `Unsupported`. Server file transfers
require a separate opt-in.

`tool` (`tool.register`, `tool.ingest`, `tool.suggest`, `tool.describe`, `tool.read`, `tool.list`, `tool.check`,
`tool.request`, `tool.grant`, `tool.deny`, `tool.revoke`, `tool.requests`, `tool.policy`, `tool.policies`)
keeps a namespace-scoped registry of tools, skills, plugins and verbs as kg entities, joins them to
capability concepts with `implements` edges, and answers what a caller may call (ADR-180).

Pack selection resolves as `--pack` > `KHIVE_PACKS` > discovered `[runtime].packs` > the
built-in selection. With no non-empty selection at any of the first three layers, the
binary loads linked packs except telemetry. Use `verbs()` for the current aggregate rather than carrying
a second hand-maintained total here.

Verb names in the `kg` pack are bare (`create`, `search`, `link`, …). Every other pack
namespaces its verbs with a `pack.` prefix (`gtd.assign`, `memory.recall`,
`brain.feedback`, `comm.send`, `schedule.remind`, `knowledge.search`, `session.store`).

---

## DSL syntax

The `request` tool takes one string argument, `ops`, in one of four forms.

### Single op

```
request(ops="search(kind=\"entity\", query=\"LoRA\")")
```

### Parallel batch

Up to 100 ops, run with no ordering guarantee between them:

```
request(ops="[memory.recall(query=\"x\"), memory.remember(content=\"y\")]")
```

### Chain

Ops separated by `|` run sequentially; `$prev` resolves against the immediately
preceding op's result (not any earlier op — non-adjacent dependencies require splitting
into separate `request` calls):

```
request(ops="create(kind=\"concept\", name=\"X\") | link(source_id=$prev.id, target_id=\"<uuid>\", relation=\"extends\")")
```

`$prev` path extraction:

| Form                | Meaning                |
| ------------------- | ---------------------- |
| `$prev`             | the full prior result  |
| `$prev.field`       | a nested object field  |
| `$prev.items[0].id` | array index then field |
| `$prev[2]`          | top-level array index  |

A quoted string containing `$prev` is promoted to a substitution automatically
(`id="$prev.id"` behaves the same as `id=$prev.id`). To pass the literal four
characters `$prev`, escape it: `"\\$prev"`.

### JSON form

Equivalent to parallel batch, for callers that prefer to build JSON directly:

```
request(ops="[{\"tool\":\"search\",\"args\":{\"kind\":\"entity\",\"query\":\"LoRA\"}}]")
```

JSON form only supports independent ops — a literal `$prev` anywhere in JSON form is a
parse error (`DslError::PrevRefInJsonForm`), since JSON form has no chain syntax.

### Parser constraints (source: `khive-request`, ADR-016)

- **`MAX_OPS` = 100** per request; exceeding it is `DslError::TooManyOps`.
- **`$prev` is chain-only.** Using it outside a `|` chain, or anywhere in JSON form, is
  rejected at parse time.
- **Write-key conflict detection**: a parallel batch where two ops target the same UUID
  via `update`/`delete` (`id`), `merge` (`into_id`/`from_id`), or `link`
  (`source_id`/`target_id`) is rejected before any op dispatches, rather than racing.
- **`RESERVED_ENVELOPE_ARGS`** (`presentation`, `presentation_per_op`) are envelope-level
  fields on the `request` tool call itself; passing them inside a verb's own argument
  list is rejected (`DslError::ReservedEnvelopeArg`).
- Mixing `,` and `|` at the top level is rejected (`DslError::MixedSeparators`).
- Only single-level `pack.verb` names are supported — `a.b.c` is
  `DslError::UnsupportedVerbNesting`.
- Argument values are JSON literals. Strings must be double-quoted, including inside
  DSL function-call form — a bare word as a value fails at the assignment, even
  standalone.

## Response envelope

Every op returns its own `ok`/`error` outcome; a batch's per-op failure does not abort
its siblings (chain failures do abort the remainder of the chain):

```json
{
  "results": [
    { "ok": true, "tool": "search", "result": { "...": "..." } },
    {
      "ok": false,
      "tool": "get",
      "domain_disposition": "unknown",
      "error": {
        "kind": "runtime_error",
        "message": "not found: ...",
        "domain_disposition": "unknown"
      }
    }
  ],
  "summary": { "total": 2, "succeeded": 1, "failed": 1, "aborted": 0 }
}
```

`aborted` counts ops skipped after an earlier failure in a `|` chain; it is always 0 for
parallel batches, since parallel failures do not cascade.

Every `ok: false` entry has a required top-level `domain_disposition`. Inspect it
before retrying: `ok: false` alone does not mean that a write failed to commit.

| `domain_disposition` | Meaning and response                                                                                                                                                                                                                           |
| -------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `committed`          | The domain operation completed before a later audit or response failure. Read `error.domain_result` for its canonical result; if the result was omitted for a size/depth limit, read the stored outcome back. Do not repeat the write blindly. |
| `not_committed`      | This operation has a proven pre-dispatch refusal or another explicitly proven no-write outcome. Aborted chain operations always have this value.                                                                                               |
| `unknown`            | The operation's effects are not established. Reconcile by a known operation/record identity before deciding whether to retry.                                                                                                                  |

Non-aborted failures retain an `error` object, whose `domain_disposition` matches
the entry-level field. Aborted entries have no `error` object. A required audit
append failure after a committed write still counts as failed and keeps `ok: false`;
the new entry-level field makes that committed outcome visible beside `ok`.
Presentation and daemon frame-budget omission preserve this disposition. See
[ADR-133 Amendment 3](../adr/ADR-133-incidental-writes-off-the-request-hot-path.md#a31-the-error-carries-a-machine-readable-domain-disposition).

A successful entry can also carry a transport-owned `advisories` array beside `result`.
These warnings describe execution context without changing the verb's canonical result or
the batch summary. Presentation and output-format transforms apply only to `result`, and
frame-budget degradation preserves advisories. For example, inspecting a read-only snapshot
returns normal verb data while making the missing durable dispatch audit explicit:

```json
{
  "ok": true,
  "tool": "stats",
  "result": { "entities": 42 },
  "advisories": [
    {
      "code": "audit_persistence_skipped_read_only",
      "severity": "warning",
      "component": "audit_event_store",
      "reason": "read_only_backend",
      "message": "operation completed, but its dispatch audit event was not persisted because the audit backend is read-only"
    }
  ]
}
```

That advisory appears on successful non-help operations only. Failed, aborted, and
`help=true` entries do not claim that an audit write was skipped.

---

## `kg` pack — 31 verbs

Base substrate verbs, bare names (no `kg.` prefix). Category is the illocutionary act
(Searle 1976): Assertive = retrieves state, Commissive = commits a persistent change,
Declaration = changes institutional status by fiat.

### `schema` — Assertive

Report the full, unfiltered vocabulary and declared endpoint matrix for the loaded
registry. Accepts no parameters or filters.

```text
schema()
```

Returns `entity_kinds`, `note_kinds`, `edge_relations`, `endpoint_rules`,
`packs_loaded`, their `counts`, and a content hash in `contract_version`. Endpoint
rows retain their base or pack origin, source and target substrates, and optional
entity types. A base `*` means any entity kind, not any substrate. These declarations
do not replace link validation or authorization.

### `create` — Commissive

Create an entity or note (singleton) or a batch of entities and notes (bulk via `items`).

Singleton writes preserve the complete source in storage and FTS. If a configured embedder
receives a UTF-8-safe bounded prefix, the successful response includes a `warnings` array; the
warning is derived from the embedding outcome, not from a separate registry prediction.

A singleton note create may carry `key`, an immutable namespace/kind identity. An occupied key
refuses with the conflict error `key_conflict`; `existing_id` is disclosed under the same rule as
`restore_key_conflict` below, only when a `list` check for that namespace/kind/key is allowed.
When the new create's `content` and `properties` are exactly equal to the live holder's and
disclosure is allowed, the call instead returns `{id, created: false}` for the existing note, with
no mutation and no version change: a caller can safely repeat a keyed create without checking
first. An exact replay runs none of the create's own preparation, so it succeeds even when an
`annotates` target named by the request no longer exists or its embedding model is not registered. A
fresh insert under a supplied key returns the full note object with `created: true` added,
so the two outcomes are distinguishable without a second round trip. A create without `key` keeps
its existing response shape and carries no `created` field.

An entity create may carry `aliases`, other exact names the entity answers to in `resolve` and
text search. Aliases are a set: order and repeats do not matter. Each is non-empty, at most 512
UTF-8 bytes, without U+0000, and passes the secret gate before any key lookup. An alias equal to
the entity's name is not stored; the response, or the bulk item's result, lists it in
`aliases_not_stored`. Aliases on a note, or a top-level `aliases` beside `items`, are refused.
Entity reads return `aliases`, each `{alias, origin}` with origin `caller`, `rename` or `merge`,
and omit the field when the entity has none.

| Param               | Type            | Required    | Notes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| ------------------- | --------------- | ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `key`               | string          | no          | Singleton notes and entities, and a bulk entity item's own field. At most 512 UTF-8 bytes, no U+0000. An entity key is scoped to the base entity kind and released when the entity is deleted. See the exact-replay behavior described above; `on_key` sets what a differing entity replay does.                                                                                                                                                                                                                                                                                                                                                                                                             |
| `on_key`            | string          | no          | Keyed entity creates, singleton or a bulk entity item's own field; the one value is `"update"`. A held key with a different payload updates the holder to the request's payload and answers `created: false, updated: true` in place of `key_conflict`. The request replaces the holder's name, description, entity type, tags, properties and caller aliases; an optional field it leaves out is cleared. Needs update permission on the holder. Cannot be combined with `edges`, `embed` or fences.                                                                                                                                                                                                        |
| `aliases`           | array\<string\> | no          | Entities only, singleton or as a bulk entity item's own field: other exact names of the entity, described above.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `kind`              | string          | conditional | Substrate (`entity`\|`note`) or granular kind (`concept`, `document`, `observation`, …). Required for the singleton path; not required when `items` is present.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `name`              | string          | no          | Entity name (singleton).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `entity_kind`       | string          | no          | concept\|document\|dataset\|project\|person\|org\|artifact\|service\|resource (when `kind="entity"`).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `note_kind`         | string          | no          | observation\|insight\|question\|decision\|reference (when `kind="note"`).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `content`           | string          | no          | Note body text (singleton notes).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| `embedding_content` | string          | no          | Singleton `kind="note"` only. A non-empty proper prefix of `content` sent to the vector embedder instead of the full text, for content that exceeds an embedder's input cap. Stored and FTS-indexed content are always the full `content`; this only overrides the vector-embedding input.                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `description`       | string          | no          | Entity free-text description.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `tags`              | array\<string\> | no          | Tag list.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `entity_type`       | string          | no          | First-class type tag, e.g. `"paper"`, `"algorithm"`, `"tool"`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `properties`        | object          | no          | Arbitrary JSON properties.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `items`             | array\<object\> | no          | Bulk creation, entity and note items mixed freely. An entity item is `{kind, name, entity_kind?, entity_type?, description?, properties?, tags?}` (nonempty `name` required). A note item is `{kind, content, note_kind?, name?, salience?, properties?, tags?}`; `content` is required, and `kind` is either a granular note kind or `"note"` (defaults to `observation` like singleton `create`). A field that belongs to the other substrate, or any field not listed here, fails that item. `edges`, `annotates`, fences, and per-item embedding overrides are refused, not silently ignored. Capped at 1000 items/request. Bulk-created entities and notes both skip embedding until a later `reindex`. |
| `atomic`            | bool            | no          | Bulk path. Default true (including when omitted) = every item is validated and prepared before any write, then all items commit in one transaction or none do. `false` = after whole-envelope validation, each item is parsed, validated and committed independently in index order; one item's failure never blocks a valid sibling.                                                                                                                                                                                                                                                                                                                                                                        |
| `verbose`           | bool            | no          | Bulk path. When true, each `results[]` entry carries the full committed record instead of just `id`/`kind`, and entity items are also listed in `entities`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |

Every bulk response carries a mandatory index-aligned `results` array, one entry per submitted
item, alongside the existing `attempted`/`created`/`skipped`/`failed` counters (`skipped` stays
`0`, because this surface adds no deduplication). A successful entry is
`{"index": 0, "ok": true, "result": {"id": "<uuid>", "kind": "concept", "created": true}}`, with
the full record in `result` when `verbose` is set. A failed entry is
`{"index": 1, "ok": false, "domain_disposition": "not_committed", "error": {...}}`; a genuinely
ambiguous storage outcome carries `domain_disposition: "unknown"` instead. Under `atomic: true` a
rollback returns no successful item receipts at all: the call itself becomes an error, not a
`results` array with `ok: false` entries.

```
request(ops="create(kind=\"concept\", name=\"RoPE\", description=\"Rotary position embedding\")")
```

A singleton entity or note create can return `post_commit_degradations` alongside its
committed `id`, with entries such as `{"stage":"event_append","error":"..."}`. This
means the record exists but the later telemetry write failed. Reconcile the returned id;
retrying `create` would make a duplicate.

### `attach` — Commissive

Add or replace one role on an existing entity or note from base64 `bytes`:

```text
attach(id="<record UUID>", role="markdown", bytes="aGVsbG8K", media_type="text/markdown")
```

Returns `id`, `role`, `content_ref`, `size`, `media_type` and `replaced`. Publication
confirms blob bytes before committing the attachment row. Generic publication
refuses pack-owned authenticated roles and secondary-backend mutations. See
[record attachments](../../crates/khive-pack-kg/docs/api/attachments.md).

### `get` — Assertive

Fetch any record by UUID (auto-detects entity/note/edge/event/proposal). Returns the bare record with no envelope: `kind` is the granular kind (`concept`, `task`, `observation`, ...), `entity_type` is the governed subtype when one is set, and an entity's vocabulary type lives at `properties.type`.

When an entity id was consumed by a merge, default `get` follows `merged_into` to the
first live kept entity. Its response adds `redirected_from`, an ordered array of the
merged ids traversed; a live id has no such field. `include_deleted=true` takes
precedence and returns the requested tombstone with its `merged_into` pointer.
Cycles and overlong chains fail with `redirect cycle detected` and
`redirect chain too long` respectively. The kept id is checked by the Gate before
its entity is returned.

| Param             | Type | Required | Notes                                                                                                                                                   |
| ----------------- | ---- | -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `id`              | uuid | yes      | Full UUID or short hex prefix (min 8 chars).                                                                                                            |
| `include_deleted` | bool | no       | Return a caller-owned soft-deleted entity, note, or edge without chasing a merge redirect (default false); accepts a full UUID or unique 8+ hex prefix. |
| `parse_content`   | bool | no       | Default false. Parse a returned note's `content` as JSON; invalid JSON refuses with the note id and field. No effect on non-note records.               |

```
request(ops="get(id=\"3f2a9c1e\")")
```

The returned object has the full substrate shape documented under `list` below. For an edge,
`get` additionally returns `annotations: Note[]`. The array is always present (empty when no live
notes annotate the edge), and each full note object includes `annotation_edge_id`, the UUID of the
`annotates` edge connecting that note to the fetched edge. Because `get` is a by-ID operation,
annotation discovery is namespace-agnostic under ADR-007, matching the fetched edge itself.

`hydrate=["markdown", ...]` returns selected attachment bytes as base64. With
attachments present, the default response adds a role-keyed `attachments` metadata
object and never inlines bytes. An unknown requested attachment role is an error.

### `restore` — Declaration

Restore a caller-owned soft-deleted entity, note, or edge. Restoring a live record is an
idempotent no-op. A note restore refuses with the conflict error `restore_key_conflict` when
another live note already holds the same namespace/kind/key identity (details: `reason`, `key`,
`existing_id`); neither record is changed. An entity that was merged into another
entity is a merge tombstone, not a plain soft delete: restore refuses it with `merge_tombstone`
and names the kept id. A tombstone the caller does not own is answered not found, with or
without a `kind` hint; the hint is compared only after ownership is established.

| Param  | Type   | Required | Notes                                                         |
| ------ | ------ | -------- | ------------------------------------------------------------- |
| `id`   | uuid   | yes      | Full UUID or unique short hex prefix of the tombstone.        |
| `kind` | string | no       | `entity`\|`note`\|`edge`, or a registered granular kind hint. |

### `list` — Assertive

List live records with optional filtering. `list` does not accept `include_deleted` and always excludes soft-deleted rows.

Every row of every kind and page form carries `full_id`, the whole UUID. Agent
presentation shortens `id` and leaves `full_id` whole, so a listed row can be
passed to `get`, `update` or `link` as it stands.

For entity `entity_type` filtering, the non-null column takes precedence. Only
when it is null does `list` compare a string-valued `properties.type`, before
pagination. Returned fields and stored rows are unchanged; a matched legacy row
can still return `entity_type: null`. This fallback is specific to `list`, not
`search`.

| Param                        | Type                     | Required | Notes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| ---------------------------- | ------------------------ | -------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `kind`                       | string                   | yes      | `entity`\|`note`\|`edge`\|`event`\|`proposal`\|`message`, or a granular kind.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `limit`                      | integer                  | no       | Default 20.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `offset`                     | integer                  | no       | Default 0; mutually exclusive with `after`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `after`                      | string                   | no       | Exact full entity/note/edge cursor UUID returned as `next_after`, or `""` to begin cursor mode. Prefixes are rejected because keyset pagination needs the stable insertion boundary.                                                                                                                                                                                                                                                                                                                                                                                                      |
| `entity_kind`                | string                   | no       | Filter when `kind="entity"`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `entity_type`                | string                   | no       | Filter by type field when `kind="entity"`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `note_kind`                  | string                   | no       | Filter when `kind="note"`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `exclude_superseded`         | bool                     | no       | Default false; memory lists only. Exclude targets of visible live incoming `supersedes` edges before pagination.                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `tags`                       | array\<string\>          | no       | Case-insensitive OR-match over entity tags or note `properties.tags`; valid for `kind="entity"` and `kind="note"`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `source_id` / `target_id`    | uuid                     | no       | Edge endpoint filters, `kind="edge"` only.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `relations`                  | array\<string\>          | no       | Edge relation filter, `kind="edge"` only.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `min_weight` / `max_weight`  | number                   | no       | Edge weight bounds, `kind="edge"` only.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `event_kind` / `event_kinds` | string / array\<string\> | no       | `kind="event"` only; additive.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| `session_id`                 | uuid                     | no       | `kind="event"` only; exact full session UUID. Prefixes are rejected because the filter needs one stable record.                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `observed`                   | array\<uuid\>            | no       | `kind="event"` only; exact full observed-record UUIDs. Prefixes are rejected.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `selected`                   | array\<uuid\>            | no       | `kind="event"` only; exact full selected-record UUIDs. Prefixes are rejected.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `thread_id`                  | string                   | no       | `kind="message"` only; complete UUID or unique 8+ hex prefix resolved across stored thread roots in the caller's effective namespace. Missing or ambiguous prefixes fail explicitly. Legacy exceptions: input that is not hex, or shorter than 8 chars, is matched exactly against stored thread labels (no match → empty list, not an error); for all-hex ≥8-char input, a stored label byte-equal to the input takes precedence over any UUID-prefix match, and a stored label differing only in ASCII case is a final fallback, consulted only when no UUID-prefix candidate resolves. |
| `direction`                  | string                   | no       | `kind="message"` only: `inbound`\|`outbound`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `from` / `to`                | string                   | no       | `kind="message"` only, sender/recipient filter.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `read`                       | bool                     | no       | `kind="message"` only.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `delivered`                  | bool                     | no       | `kind="message"` only.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `parse_content`              | bool                     | no       | Default false. Parse each returned note's `content` as JSON, including granular note kinds and keyed/cursor pages. Invalid JSON refuses with the note id and field; non-note lists are unchanged.                                                                                                                                                                                                                                                                                                                                                                                         |

```
request(ops="list(kind=\"entity\", entity_kind=\"concept\", limit=20)")
```

`exclude_superseded=true` is valid only for `kind="memory"` or
`kind="note", note_kind="memory"`. It removes a memory with a live incoming
`supersedes` edge in any namespace visible to the request, using the memory
backend. The successor need not match the list's filters or page. A soft-deleted
successor still suppresses through its live edge; restoring that successor does
not change suppression. Removing the edge lifts its effect. Hidden edges,
outgoing edges, other relations and soft-deleted edges do not trigger the filter.
This is a graph-only view, without recall's additional legacy
`properties.supersedes` interpretation or ranking. It changes no stored rows,
status, `get` results or default lists, and exposes no successor identities or
new hidden-edge count. Omission or false retains existing behavior; supplying
the option on another kind is refused, even when false. Null and non-booleans
are refused.

This filter runs before matching-row offset, limit, lookahead and continuation
selection in ordinary, insertion-cursor and keyed pagination. Keyed listing
keeps its primary-namespace note scope while checking edges in the request's
full visible namespace set. Each call scans at most 10,000 raw rows in batches
of at most 200. A capped scan reports `scan_incomplete: true` and `has_more: true`,
including an empty page; insertion and keyed cursors return the last permitted
scanned boundary. Continue with that cursor and unchanged filters. An incomplete
offset page is not proof of exhaustion and cannot guarantee forward progress,
because it rescans from the beginning; use a cursor walk beyond the scan ceiling.
No full-page, total-count or cross-page/edge-read snapshot guarantee is implied.
Cancellation and graph-read failures refuse the operation rather than returning
an unfiltered or apparently complete page.

`parse_content=true` replaces only a note's returned `content` field with its JSON value:
objects, arrays, numbers, booleans, strings, and null are supported. Omission or false preserves
the existing string representation, including whitespace and escapes. Parsing is a read projection;
storage, sibling metadata, and pagination envelopes are unchanged. It does not parse note annotations
inside a non-note `get` response. Content stays opaque to Agent presentation and format reductions,
so IDs, timestamps, nulls, and empty values inside the payload are preserved. `format=json` returns
that value directly, and `format=auto` preserves parsed values in its JSON result text.
`format=table` serializes parsed objects and arrays back to JSON strings for display only;
a parsed content array inside one `get` record does not itself become a table.
Invalid JSON under `parse_content=true` returns `invalid_input`, naming the note UUID and
`content` field; it does not fall back to a string and is distinct from the existing missing-note
refusal. One invalid returned note refuses its list operation. Both verbs reject
unknown fields by name; older servers without `parse_content` explicitly reject that parameter.

Entity and note offset pages are ordered newest first by `created_at`. Entities
that share a `created_at` follow `id` descending, notes `id` ascending, so
`list(kind="entity", entity_type="...", limit=1)` returns the newest entity of a
type. A note listing by `key_prefix` has its own order and is not covered here.
Cursor mode does not follow this order: it walks the insertion sequence, oldest
first, as described below.

Offset-mode responses always use `{"items": [...], "requested_limit": N,
"effective_limit": M, "limit_clamped": bool}`. The shape is identical whether or not the
server-side cap binds. Advance `offset` by `items.length`, not by either limit field;
`effective_limit` discloses the server cap but is not a guaranteed row count. The caps are entity
500, note 200, edge 1000, event 1000, and proposal 500. Entity, note, and edge cursor modes return
`{"entities": [...], "next_after": ...}`, `{"notes": [...], "next_after": ...}`, or
`{"edges": [...], "next_after": ...}` and always include the same limit metadata.

Set `after=""` to begin a stable cursor walk, then pass each non-null `next_after` value into the
next request with the same filters. The cursor's public value is a UUID; storage resolves it to an
immutable, database-assigned insertion sequence and performs a sequence seek. Every genuinely new id
committed after an issued boundary receives a greater sequence, so equal timestamps, backward clock
movement, and lower UUIDs cannot make it fall behind that boundary.

Cursor mode is a live walk, not an MVCC snapshot. Inserts committed before a later page query may
extend the walk. After a substrate/namespace query returns `next_after: null`, rows committed after
that terminal query require a new walk from `after=""`. Updates and deletes can change whether an
unvisited row matches the filters. A cursor that was hard-deleted, is outside the caller's visible
namespaces, or otherwise cannot be resolved returns an error instead of silently restarting. Cursor
mode and `offset` are mutually exclusive. Filtered note cursor walks may additionally return
`scan_incomplete: true` with the last safe continuation cursor when their 10,000-row safety
ceiling is reached before another matching note is proven.

Outcome-filtered event offset pages may also set `scan_incomplete: true` when their bounded
post-filter scan cannot prove exhaustion. Such a short page is not terminal: advance only by the
rows actually returned, and treat an incomplete empty page as non-resumable without a narrower
filter or a larger effective limit.

Row shape (each item in the offset or cursor envelope) depends on `kind`.
For `kind="entity"`, `"note"`, `"edge"`, and `"event"`, the row is the **full public record shape**
for that substrate, listed below in its **verbose** form (the shape returned with
`presentation="verbose"`, which is also the default for `kkernel exec` and the `khive` CLI).
This is the key difference from `search` and `neighbors` below, which both return narrow
projections regardless of presentation mode.

Every MCP call that omits `presentation` gets **Agent** mode instead (`list` is not on the
`AlwaysVerbose` verb list in `crates/khive-types/src/pack.rs`), which conditionally reshapes the
rows below (`crates/khive-runtime/src/presentation.rs`): a null field is dropped entirely rather
than returned as `null`, unless its name is on the lifecycle-preserve list (`deleted_at` among
others, but not `merged_into`/`merge_event_id`/`expires_at`); empty strings, arrays, and objects
are dropped; `id`/`source_id`/`target_id`/`merge_event_id` and other `_id`-suffixed fields are
shortened to an 8-character prefix; `created_at`/`updated_at`/`deleted_at` are
compacted to a relative or minute-truncated form; and `salience`/`decay_factor` are truncated to
3 significant figures. Pass `presentation="verbose"` to get the exact shapes below unconditionally.

- **`kind="entity"`**: `{id, namespace, kind, entity_type, name, description, properties, tags,
  created_at, updated_at, deleted_at, merged_into, merge_event_id, content_ref}`.
  `content_ref`, when present, is the compatibility projection of attachment role `content`;
  entities no longer store a writable same-named column.
  `created_at`/`updated_at`/`deleted_at` are ISO-8601 strings (the store keeps them as
  epoch-microseconds internally; the handler converts before returning).
- **`kind="note"`**: `{id, namespace, kind, status, name, content, salience, decay_factor,
  expires_at, properties, created_at, updated_at, deleted_at}`. Notes have **no top-level
  `tags` field**: unlike entities, tags live inside `properties.tags`. If the note's
  `properties.status` is set (e.g. a `gtd` task's lifecycle status, or a `comm` message's
  delivery state), the row's substrate-level `status` (normally `"active"`) is renamed to
  `lifecycle`, and the top-level `status` is replaced with the `properties.status` value,
  so a `gtd`/`comm` consumer reads the pack-level status directly off the row instead of
  digging into `properties`. When no `properties.status` is set, `status` stays the raw
  substrate value and there is no `lifecycle` key.
- **`kind="edge"`**: `{id, namespace, source_id, target_id, relation, weight, created_at,
  updated_at, deleted_at, metadata, target_backend}`.
- **`kind="event"`**: `{id, namespace, verb, substrate, actor, kind, outcome, payload,
  payload_schema_version, profile_state_version, duration_us, target_id, session_id,
  aggregate_kind, aggregate_id, created_at}`.
- **`kind="proposal"`** is a supported `list` kind but is not a full stored record: it returns a
  purpose-built projection, `{id, proposer, title, status, created_at, updated_at, expiry,
  last_decision, review_count, approve_count, reject_count}` (built in
  `crates/khive-pack-kg/src/handlers/proposal.rs`). That field set is the
  `presentation="verbose"` projection; the default Agent mode applies the same generic
  reshaping as the other `list` rows: non-lifecycle null/empty fields are omitted (a null
  `expiry`, an empty `last_decision`), ids are shortened, and timestamps are compacted.

Every row of each shape above also carries `full_id`, equal to the stored `id`. Agent mode
shortens `id` and leaves `full_id` whole.

None of these match `search`'s `{id, entity_kind|note_kind, score, title, snippet}` rows or
`neighbors`'s flat `{origin_id, id, edge_id, relation, weight, name?, kind?, entity_type?}`
rows. `search` and `neighbors` are built for ranking and graph-walking, not display: fetch the
full record with `get(id=...)` (or `list`) when you need more than what they return.

### `stats` — Assertive

Return aggregate KG substrate counts (entities, edges, notes). No params.

Besides the substrate totals, the response breaks them down. `entities_by_type` is an array of
`{"entity_type", "count"}` rows, one per stored `entity_type` label across entity kinds, and its
counts sum to `entities`. The first row is always the untyped bucket: entities whose
`entity_type` is null, with count zero when there are none. In Agent presentation that row carries
only `count`, because null fields are dropped. A backend without grouped entity reporting omits
`entities_by_type`, and the omission does not mean zero; see
[KG stats](../../crates/khive-pack-kg/docs/api/stats.md). `edges_by_relation` maps each edge
relation to its count.

The response carries a `count_scope` object stating what the counts range over:
`{"namespaces": "caller_visible", "rows": "live_only"}` — counts cover the namespaces visible to
the caller and exclude soft-deleted rows.

```
request(ops="stats()")
```

### `update` — Declaration

Patch entity, note, or edge fields. Field set depends on substrate: entities accept
`name`/`description`/`properties`/`tags`/`add_aliases`/`remove_aliases`/`keep_old_name`; notes accept
`name`/`content`/`salience`/`decay_factor`/`properties`/`tags`; edges accept
`relation`/`weight`/`properties`.

Entity/note text updates use the same full-source storage and bounded embedding contract as
singleton `create`; a successful response includes `warnings` when embedding actually truncated.

| Param            | Type            | Required | Notes                                                                             |
| ---------------- | --------------- | -------- | --------------------------------------------------------------------------------- |
| `id`             | uuid            | yes      | Record to patch.                                                                  |
| `kind`           | string          | no       | Substrate hint (`entity`\|`note`\|`edge`); omit to resolve from the UUID.         |
| `name`           | string          | no       | Entities and notes.                                                               |
| `description`    | string          | no       | Entities only.                                                                    |
| `content`        | string          | no       | Notes only (body text).                                                           |
| `salience`       | number          | no       | Notes only, 0.0–1.0.                                                              |
| `decay_factor`   | number          | no       | Notes only, >= 0.                                                                 |
| `relation`       | string          | no       | Edges only, one of the 20 canonical relations.                                    |
| `weight`         | number          | no       | Edges only, 0.0–1.0.                                                              |
| `properties`     | object          | no       | Shallow-merged in.                                                                |
| `tags`           | array\<string\> | no       | Entities and notes: replaces the tag list; omission preserves it, `[]` clears it. |
| `add_aliases`    | array\<string\> | no       | Entities only: aliases to add, as a set.                                          |
| `remove_aliases` | array\<string\> | no       | Entities only: caller aliases to remove.                                          |
| `keep_old_name`  | bool            | no       | Entities only, default true: keep the old name as a `rename` alias.               |

Note tags remain stored and returned in `properties.tags`. Updating that property directly
also replaces the list. When a request supplies both `tags` and `properties.tags`, top-level
`tags` wins, including `tags=[]`; tags are never unioned. Other properties are shallow-merged
as usual.

`add_aliases` and `remove_aliases` apply to entities. An alias the entity already holds, of any
origin, is left as it is; one equal to the entity's name after the update is not stored and is
listed in `aliases_not_stored`. `remove_aliases` removes caller aliases only: anything it did not
remove, a rename or merge alias included, is listed in `aliases_not_removed`, which is not an
error. One alias in both lists is refused. An update that renames an entity to one of its caller
aliases removes that alias. A change to the aliases reindexes the entity.

An entity update that changes the name keeps the old name as an alias of origin `rename`, so
`resolve` still finds the entity by it. `keep_old_name=false` stores no alias, as a split that
hands the old name to another entity needs. Either way an alias the entity holds equal to the new
name is removed whatever its origin, and the `entity_updated` event names `previous_name` and
`name`.

An unfenced note update whose normalized patch equals the stored value is a no-op: the stored row
comes back with `unchanged: true`, and `version` and `updated_at` do not move. A note update that
names `expected_version` is always a write when it is accepted, identical patch included: the
version advances by exactly one and `unchanged` is never set, because the version a fenced write
mints is the only thing a rival writer can fail against.

```
request(ops="update(id=\"<uuid>\", salience=0.7)")
```

### `delete` — Declaration

Soft or hard delete a record.

| Param  | Type   | Required | Notes                                                                    |
| ------ | ------ | -------- | ------------------------------------------------------------------------ |
| `id`   | uuid   | yes      | Record to delete.                                                        |
| `kind` | string | no       | Substrate hint; omit to resolve from the UUID.                           |
| `hard` | bool   | no       | Default false (soft delete). True permanently removes with edge cascade. |

```
request(ops="delete(id=\"<uuid>\")")
```

Entity and note deletes return `deleted: true` and the `id` after the row change commits,
even if a later index cleanup or event append fails. In that case the response also
contains `post_commit_degradations` entries with `stage` (`fts_cleanup`,
`vector_cleanup`, or `event_append`) and `error`. A failed index cleanup can leave a
stale search entry; use the returned id to reconcile it instead of repeating the delete.

### `merge` — Declaration

Deduplicate two entities or notes. Returns `{kept_id, removed_id, edges_rewired,
edges_contract_skipped, edge_conflict_preimages, properties_merged,
tags_unioned, content_appended, dry_run, aliases_added, keys_moved, keys_rewritten,
keys_already_held, key_conflicts}` — chain with `$prev.kept_id`, **not**
`$prev.id` (merge has no top-level `id` field). When rewiring collides with an
existing edge natural key, `edge_conflict_preimages` records the surviving edge
id, the complete dropped edge, and any incident annotation edges removed by the
hard-delete cascade. The same preimages are stored in the merge audit event.
When the surviving entity or note is reindexed and an embedder bounds its input, the successful
response also includes the standard embedding-truncation `warnings` advisory.

Entity merges pass a cheap safety floor first: the two records must share an
entity kind, carry similar names, and not be owned by disjoint projects. A merge
that fails it is refused with a conflict error naming the check in
`details.guard` and what the check compared in `details.compared`. Under
`dry_run=true` that refusal is returned as the plan instead of as an error —
`{dry_run: true, would_merge: false, refused_by, compared, into_value,
from_value, detail}` — so a dry run predicts the floor rather than failing on
it. Every `dry_run` response carries `would_merge`.

An entity merge also carries names and keys to the kept entity; on a note merge these fields are
empty. `aliases_added` lists the names added as `merge` aliases: the merged-away entity's name and
aliases, and the kept entity's previous name when the merge takes the other name. No alias equal
to the kept name is stored. `keys_moved` lists each key moved to the kept entity as
`{kind, key, from_kind}`, and `keys_rewritten` counts those whose kind changed, which only a forced
merge of two kinds does. `keys_already_held` lists the `{kind, key}` pairs the kept entity already
held; their rows on the merged-away entity are dropped. A key that another live entity holds under
the kept entity's kind refuses the merge with a conflict error naming `merge_key_conflict` in
`details.reason` and the keys in `details.conflicting_keys`, each with `existing_id` only when the
caller may list that entity, and nothing is written. Under `dry_run=true` the same keys come back
in `key_conflicts`, with `would_merge: false` and `refused_by: "merge_key_conflict"`.

| Param     | Type | Required | Notes                                                                        |
| --------- | ---- | -------- | ---------------------------------------------------------------------------- |
| `into_id` | uuid | yes      | Entity that survives the merge (canonical).                                  |
| `from_id` | uuid | yes      | Entity merged from; soft-deleted afterward.                                  |
| `dry_run` | bool | no       | Return the plan without mutating or emitting.                                |
| `force`   | bool | no       | Skip the entity safety floor; the caller takes responsibility for the merge. |

```
request(ops="merge(into_id=\"<canonical-uuid>\", from_id=\"<dup-uuid>\")")
```

### `search` — Assertive

Hybrid FTS + vector search with RRF fusion.

| Param                | Type    | Required | Notes                                                                                                                                                                        |
| -------------------- | ------- | -------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `kind`               | string  | yes      | Substrate or granular kind to search.                                                                                                                                        |
| `query`              | string  | yes      | Free-text query.                                                                                                                                                             |
| `text_mode`          | string  | no       | KG entity/note lexical matching: `all_terms` (default, including null) or `any_term`; does not change the vector arm.                                                        |
| `limit`              | integer | no       | Default 10.                                                                                                                                                                  |
| `entity_kind`        | string  | no       | Entity-substrate searches only.                                                                                                                                              |
| `entity_type`        | string  | no       | Entity-substrate searches only.                                                                                                                                              |
| `note_kind`          | string  | no       | Note-substrate searches only.                                                                                                                                                |
| `include_superseded` | bool    | no       | Note-substrate searches only; default false excludes notes targeted by a `supersedes` edge.                                                                                  |
| `properties`         | object  | no       | Match records whose properties contain all listed key=value pairs, applied before result truncation inside a bounded candidate window.                                       |
| `tags`               | array   | no       | OR-match against tags; entity tags matched at the SQL level, note tags read from `properties.tags`.                                                                          |
| `min_rank_score`     | number  | no       | Inclusive deterministic rank floor in [0,1], default 0; applied after fusion and modifiers, before the final limit. Strategy/query-local, not calibrated relevance.          |
| `min_score`          | number  | no       | Deprecated exact alias of `min_rank_score` in v0.8. Supplying both names is invalid, even when equal.                                                                        |
| `order_by`           | string  | no       | `score` (default), `created_at`, or `updated_at`; timestamps sort newest first after the rank floor, within the bounded candidate window.                                    |
| `created_after`      | string  | no       | Inclusive RFC 3339 lower bound on record `created_at`; at most nine fractional-second digits.                                                                                |
| `created_before`     | string  | no       | Inclusive RFC 3339 upper bound on record `created_at`; at most nine fractional-second digits. Must not precede `created_after`.                                              |
| `follow`             | string  | no       | Edge relation to follow outward from each hit; adds `followed` (summary neighbor rows of the targets) and `followed_truncated` (more than 100 targets). Single-backend only. |

```
request(ops="search(kind=\"entity\", query=\"knowledge graph runtime\", limit=10)")
```

`entity_kind` and `note_kind` are compatibility filters for the corresponding
substrate-level `kind`. A granular discriminator such as `kind="concept"` or
`kind="observation"` may be paired with the same compatibility value, but a
contradiction is rejected. Entity-only fields on a note search and note-only
fields on an entity search are also rejected explicitly; they are never
ignored. `properties` must be an object and `tags` must be an array of strings.
The same validated request is used for single- and multi-backend execution.

`follow` names one edge relation, such as `instance_of`, to follow outward from
each hit. Every hit then carries `followed`, the targets its outgoing edges of
that relation reach, as the rows `neighbors(projection="summary")` returns, read
with the same visibility and mailbox rules. `followed_truncated` is true when a
hit has more than 100 such targets. A symmetric relation is followed both ways,
as `neighbors` follows it. A multi-backend search refuses `follow`; call
`neighbors` on each hit there.

Creation-time bounds apply to both entities and notes, independently of `order_by`,
and combine with kind, tags and entity-type filters. Omitted or null bounds are
unrestricted. Offset spellings are compared as instants, retaining nanosecond input
precision against stored microsecond timestamps; more than nine fractional digits
is refused rather than rounded. Equal endpoints include a record at that instant.

Time filtering reads metadata for the returned candidate window (`limit × 50`,
capped at 500 per backend), before ordering and the final limit. Coordinated
search combines those backend windows, so its merged window can exceed 500.
Filtering can return fewer hits even
when other matching records exist outside that window. It is not an exhaustive
time-range scan and does not use the larger runtime window available to property
and tag pushdown. These bounds are carried through coordinated search too.

In multi-backend mode a backend failure with surviving hits yields those hits
with `status: "partial"`, deprecated `partial: true`, `missing_backends`, and a
`backend_errors` object mapping each retained failed backend to its bounded,
credential-masked backend id and cause. Masked backend ids use a stable hash
suffix so distinct failed legs remain distinguishable. These fields sit beside `result` and survive
presentation and response-frame compaction. If no hit survives filtering, the
operation is `ok: false` with `error.kind="search_incomplete"`; the structured
error carries the same diagnostics. `backend_errors_truncated` plus
`backend_errors_omitted` explicitly report causes omitted by safety bounds.
The masking uses ADR-115 Amendment 2's permanent `McpDiagnostic` surface. Diagnostics are response
data rather than durable records and can neither consume a manifest exemption nor produce a secret
gate stamp or exemption-success event.
When every failed leg is structurally classified as `timeout`, the error has
`retryable: true` and a positive `retry_after_ms`; any non-timeout leg keeps
`retryable: false` and omits `retry_after_ms`. Classification and pacing use the
full pre-truncation failure set. The server pace is 2,000ms plus 250ms for each
failed backend after the first, capped at 10,000ms.

Clients that act on `retryable: true` are expected to use at most three total
attempts per logical request. Before retry _n_ (starting at 1), wait
`max(retry_after_ms, 2000) * 2^(n - 1)` milliseconds plus nonnegative random
jitter no greater than half that base; never retry sooner than the server's
value. A breaker keyed by the failed backend set opens after three consecutive
all-timeout outcomes, suppresses both first attempts and retries for 30 seconds,
then admits one half-open probe. Success closes the breaker; another
all-timeout outcome reopens it for 30 seconds. A client that does not implement
the complete attempt budget, backoff, and breaker policy must not retry this
error automatically.

Every successful KG search also carries `arm_participation` beside `result`;
`search_incomplete` carries the same object inside `error`:

```json
{
  "arm_participation": {
    "text": {
      "status": "ran",
      "candidate_count": 0,
      "mode": "all_terms",
      "reason": "No text candidate survived matching, filtering, fusion, and the result limit. Plain text search combines normalized term groups conjunctively; try fewer terms."
    },
    "vector": { "status": "ran", "candidate_count": 8 }
  }
}
```

Each arm status is `ran`, `skipped`, or `error`. The text arm always reports
its effective `mode`; the vector arm has no mode. Text `ran` with zero final
candidates carries the exact all-terms reason shown above, or the shorter
`No text candidate survived matching, filtering, fusion, and the result limit.`
for `any_term`. Other text statuses and positive counts omit `reason`.
An arm with `status: "ran"` and zero candidates completed but contributed no
final hit; `skipped` means it was
not selected (for example, vector search without a configured embedding model);
and `error` means that arm itself failed on at least one backend where it was
selected — including a backend whose _other_ arm completed normally. A backend
whose text leg completes and whose vector leg alone fails is therefore not
"missing": it still contributed usable text hits, so it does not appear in
`missing_backends` or `backend_errors`, and the response keeps
`status: "complete"`. `arm_participation.vector.status` is the only place that
failure surfaces on such a response — `text` still reports `"ran"`. A response
is `"partial"` (with `missing_backends`/`backend_errors`) only when a whole
backend's search failed outright — auth, timeout, or a failed text leg — not
merely one of its arms. On such degraded responses, the bounded reason stays in
`backend_errors`; its `kind` is the single constant `backend_error` in v0.8.0,
and the two-value `timeout | backend_error` vocabulary of ADR-130 Amendment 2
ships in v0.9.0. Arm entries do not duplicate those messages. `candidate_count`
counts final hits
whose `source` includes the arm, after server filters and the result limit, so a
`both` hit increments both counts and each count is bounded by `limit`.

This per-arm tolerance applies to the coordinated multi-backend search path,
for both entity and note substrates. A single-backend deployment (the
default — no coordinator installed) has no per-backend fan-out to isolate a
failing arm from: a vector-arm failure there fails the whole search call, and
the response carries no `arm_participation` at all.

For an entity-name presence check, issue the short bare canonical name and
require the matching row itself to report `source: "text"` or `"both"`. An
all-vector response, or text-arm status `error`/`skipped`, is not evidence that
the name is absent. This check uses the default `all_terms` mode; an `any_term`
hit matching only one token does not establish the full canonical name. Long
keyword-dense queries may legitimately report text
`ran` with `candidate_count: 0` because the lexical expression is selective;
the explicit arm evidence makes that different from a silent skip or failure.

Response shape (`kind="entity"` rows, `presentation="verbose"`):

```json
[
  {
    "id": "3f2a9c1e-...",
    "entity_kind": "concept",
    "rank_score": 0.0909,
    "rank_score_kind": "rrf",
    "signals": { "keyword_score": 12.5 },
    "score": 0.0909,
    "title": "LoRA",
    "snippet": "matched text from the description/properties"
  }
]
```

`kind="note"` rows are identical except the kind field is named `note_kind` instead of
`entity_kind`. That kind field is present on every row in the verbose shape above but is `null`
in the rare case where the record was deleted between the search hit and the metadata lookup
that fills it in; `title`/`snippet` are `null` for the same reason, or when the underlying
FTS/vector hit carried no snippet text. `search` is not on the `AlwaysVerbose` verb list
(`crates/khive-types/src/pack.rs`), so a call that omits `presentation` gets Agent mode instead:
`entity_kind`/`note_kind`/`title`/`snippet` are omitted from the row entirely when `null` rather
than returned as `null` (they are not on the lifecycle-preserve list), and `id` is shortened to
an 8-character prefix (`crates/khive-runtime/src/presentation.rs`).

`rank_score` is the deterministic ordering value under the strategy named by
`rank_score_kind`: `rrf`, `vector`, `keyword`, `weighted`, or `union`. It is not
a probability, a percentage match, or comparable across queries. In v0.8,
deprecated `score` equals `rank_score` exactly after conversion to JSON. The
`min_rank_score` range is an input constraint, not a calibration claim.

`signals` carries available pre-fusion `vector_similarity` and/or `keyword_score`.
Absent evidence keys are omitted, never synthesized as zero. Component scores
are scoped to the producing backend and model; vector similarities from different
embedding models are not comparable. Canonical evidence-free hits carry `{}`;
Agent presentation drops that empty object and rounds ranking and signal values
to three significant figures after all ranking and filtering decisions.

The local RRF construction differs by substrate:

- **Entity** (`crates/khive-runtime/src/retrieval.rs`): each retrieval leg (lexical, vector) that
  returns the entity contributes `1 / (k + rank)` with `k = 10`; contributions from every leg
  that hit the entity are summed, then a flat `+0.5` boost is added when the entity's title is
  an exact case-insensitive match for the query. A single-leg rank-1 hit is `0.0909`; an entity
  hit by both legs at rank 1, with an exact title match, would score `1/11 + 1/11 + 0.5 ≈ 0.682`.
- **Note** (`crates/khive-runtime/src/operations.rs`): the same per-leg RRF sum, but with `k = 60`,
  is then multiplied by a salience-derived weight, `0.5 + 0.5 * salience` (salience defaults to
  `0.5` when unset), so the fused rank score is scaled down for low-salience notes and left
  closer to unscaled for high-salience ones.

Both local modifiers retain kind `rrf` and leave component signals unchanged.
A coordinator with one selected backend preserves that backend's hit. With
multiple selected backends, it sums deterministic outer RRF contributions and
publishes kind `rrf`. For a repeated ID, the complete signal set comes from the
hit with the best within-backend rank, ties following deterministic backend
order; it is never combined across backends.

This row shape never includes the full entity/note record (no `description`, `content`,
`properties`, or `tags`) in either presentation mode, only enough to rank and
identify the hit. It diverges from both `neighbors` and `list`'s row shapes above; see `list`'s
"Row shape" note above for the full comparison.

### `link` — Commissive

Create or replace a typed directed edge. The natural key is
`(namespace, source_id, target_id, relation)` after symmetric endpoint
canonicalization. A live match retains its row ID and creation time while
replacing weight and metadata. A soft-deleted match is refused unless the
caller explicitly opts into restoration.

| Param       | Type   | Required | Notes                                                                                                                                                                                                                                                                                                       |
| ----------- | ------ | -------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `source_id` | uuid   | yes      | Source node.                                                                                                                                                                                                                                                                                                |
| `target_id` | uuid   | yes      | Target node.                                                                                                                                                                                                                                                                                                |
| `relation`  | string | yes      | One of the 20 canonical relations: `contains`\|`part_of`\|`instance_of`\|`links_to`\|`located_in`\|`extends`\|`variant_of`\|`introduced_by`\|`supersedes`\|`derived_from`\|`precedes`\|`depends_on`\|`enables`\|`implements`\|`competes_with`\|`composed_with`\|`annotates`\|`supports`\|`refutes`\|`owns`. |
| `weight`    | number | no       | Default 1.0. 1.0=definitional, 0.7-0.9=strong, 0.4-0.6=plausible.                                                                                                                                                                                                                                           |
| `metadata`  | object | no       | Edge metadata. On a live natural-key match this replaces the prior metadata object; it is not merged.                                                                                                                                                                                                       |
| `resurrect` | bool   | no       | Default `false`. Set `true` to restore a soft-deleted natural-key edge; omission never clears `deleted_at`.                                                                                                                                                                                                 |

```
request(ops="link(source_id=\"<uuid-a>\", target_id=\"<uuid-b>\", relation=\"extends\")")
```

The singleton response contains the persisted edge plus `mutation`, one of
`created`, `updated`, or `resurrected`. Bulk summaries report those three
counts separately; verbose bulk rows carry the same per-edge field. Every
successful mutation emits `LinkCreated` (create) or `EdgeUpdated`
(replacement/restoration), with the previous edge snapshot for non-create
mutations. `list(kind="event", observed=["<edge-uuid>"])` therefore retrieves
the edge's mutation history.

### `neighbors` — Assertive

Immediate graph neighbors. For an anchor that is not a memory row, a call without an explicit `limit` returns a bare array of hits. A call anchored on a memory row always returns the object shape, `{"neighbors": [...], "next_after": null, "hidden_incoming_edges": {"total": n, "by_relation": {"<relation>": n}}}` when no `limit` is given; `hidden_incoming_edges` counts the incoming memory edges stored in namespaces the caller cannot read and discloses no endpoint id, namespace or content. `by_relation` lists each relation of the request's filter, or with no filter each relation whose count is above zero; the count is 0 for direction `outgoing`. An explicit `limit` returns a page instead, with `hidden_incoming_edges` added for a memory anchor: `{"neighbors": [...], "next_after": <cursor or null>, "requested_limit": N, "effective_limit": M, "limit_clamped": bool}`, so a dense node can be walked in bounded steps. Each record hit carries `origin_id` for the queried node, `edge_id`, `relation`, `weight`, and the neighbor's `id`, `kind` and `name`; `include_entity_type=true` adds `entity_type` when the neighbor has one.

Each returned hit includes `origin_id`, the resolved queried node. This lets
batch callers verify that every result is associated with the submitted root.

| Param            | Type            | Required | Notes                                                                                                                                                                                                                                                                                                                                                                               |
| ---------------- | --------------- | -------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `id`             | uuid            | yes      | Node whose neighbors to return. The legacy `node_id` input alias is still accepted.                                                                                                                                                                                                                                                                                                 |
| `direction`      | string          | no       | `outgoing`\|`incoming`\|`both` (default `both`).                                                                                                                                                                                                                                                                                                                                    |
| `relations`      | array\<string\> | no       | Restrict to these relation types.                                                                                                                                                                                                                                                                                                                                                   |
| `min_weight`     | number          | no       | Exclude edges below this weight.                                                                                                                                                                                                                                                                                                                                                    |
| `limit`          | integer         | no       | Page size, capped at 1000; explicit values report `requested_limit`, `effective_limit`, `limit_clamped` and switch the response to the page shape. Default: every neighbor, as a bare array.                                                                                                                                                                                        |
| `after`          | string          | no       | Opaque cursor from a previous page's `next_after`; `""` starts a cursor walk. Requires an explicit `limit`. Order is weight descending, then neighbor id, then edge id.                                                                                                                                                                                                             |
| `neighbor_kinds` | array\<string\> | no       | Keep only neighbors of these entity or note kinds, applied before the limit.                                                                                                                                                                                                                                                                                                        |
| `projection`     | string          | no       | `edge` (edge identity and endpoints only), `summary` (neighbor identity and metadata), `record` (full hit, default), or `full` (the record hit plus the neighbor's `properties` and `description` and the edge's `edge_metadata`, each `null` when absent; a note neighbor in another visible namespace has `null` properties, since notes are read in the caller's own namespace). |

```
request(ops="neighbors(id=\"<uuid>\", direction=\"both\")")
```

Response shape:

```json
[
  {
    "origin_id": "<the queried node_id>",
    "id": "<neighbor node id>",
    "edge_id": "<uuid>",
    "relation": "extends",
    "weight": 0.9,
    "name": "LoRA",
    "kind": "concept",
    "entity_type": "paper"
  }
]
```

Flat rows, one per edge: never the neighbor's full entity/note record, except that
`projection="full"` adds the neighbor's `properties` and `description` (a note has properties and
no description) and the edge's `edge_metadata`. `name`, `kind`, and
`entity_type` are filled in by a batch entity+note lookup performed after the graph query, and
are **omitted from the JSON entirely (not `null`)** when that lookup can't resolve the neighbor
id (a dangling/bogus id that never matched an entity or note row). Soft-deleted entity neighbors
are a separate case: the runtime filters them out before the response is built
(`crates/khive-runtime/src/operations.rs`, `neighbors_with_query`), so a soft-deleted neighbor
produces no row at all rather than a row with omitted fields. `neighbors` is `AlwaysVerbose`
(`crates/khive-types/src/pack.rs`), so this omission behavior is unconditional regardless of
`presentation`; `search`'s `entity_kind`/`note_kind` follows the opposite rule in verbose mode
(always present, only ever `null`), but is itself omitted-when-null under the default Agent mode.
`entity_type` is included only when `include_entity_type=true` was passed, and is never set for
a note neighbor (notes have no `entity_type`).

`kind` is overloaded: for an entity neighbor it is the entity's base kind (e.g. `concept`); for
a note neighbor it is the note's kind (e.g. `observation`); annotation edges routinely link an
entity to a note, so a `neighbors` result set can mix both. There is no separate field stating
which substrate a given neighbor belongs to; disambiguate by checking `kind` against the closed
entity-kind vocabulary (§"The 9 entity kinds" in AGENTS.md) vs. the note-kind vocabulary
(§"The 5 note kinds"), or call `get(id=...)` on the neighbor's `id`.

### `traverse` — Assertive

Bounded multi-hop BFS traversal. Nodes are selected at their shallowest depth;
same-depth tie order is intentionally unspecified. Limits count non-root
first-visit nodes independently per distinct root.

| Param                | Type            | Required | Notes                                                                                                                       |
| -------------------- | --------------- | -------- | --------------------------------------------------------------------------------------------------------------------------- |
| `ids`                | array\<uuid\>   | yes      | Starting UUIDs; maximum 100 raw entries, then de-duplicated after resolve. `roots` and `start_ids` remain accepted aliases. |
| `max_depth`          | integer         | no       | Default 3; maximum 10; values above 10 are rejected.                                                                        |
| `direction`          | string          | no       | `out`/`outgoing`, `in`/`incoming`, or `both` (default `both`).                                                              |
| `relations`          | array\<string\> | no       | Restrict traversal to these relations.                                                                                      |
| `min_weight`         | number          | no       | Minimum edge weight, finite and within 0.0–1.0.                                                                             |
| `limit`              | integer         | no       | Non-root results per root; default 100, maximum 1,000.                                                                      |
| `include_roots`      | boolean         | no       | Include depth-0 roots (default `true`; they do not consume `limit`).                                                        |
| `include_properties` | boolean         | no       | Include entity properties on path nodes (default `false`).                                                                  |

One public request shares a 100,000-adjacency-row work budget and five-second
storage-expansion deadline across all roots and visible namespaces. Self-loops, parallel paths,
and rows rejected by first-visit de-duplication still consume work. Exceeding a
shape bound, work budget, or deadline returns an error and never partial paths.
Traversal reads use statement-scoped snapshots, so concurrent writes may become
visible between frontier expansions; a single old WAL snapshot is never held for
the full operation.

```
request(ops="traverse(ids=[\"<uuid>\"], max_depth=2)")
```

The response contains exactly one traversal object per distinct requested root. Each path node
has `id`, `via_edge`, and `depth`; resolvable entity and note nodes also carry `name` and `kind`.
Note enrichment matches `neighbors`, including its `[kind]` display-name fallback for a nameless
note reached through an annotation edge. `properties` remains entity-only and is included only
when `include_properties=true`.

### `context` — Assertive

Entity-anchored graph context in one call ([ADR-089](../adr/ADR-089-context-verb.md)).
Resolves anchors from `query` and/or `entity_ids`, expands 1-2 hops via the same
runtime op behind `neighbors`, and assembles a budgeted, deterministically-ordered
response — replacing a caller-side `search | neighbors` chain with a single
round-trip. `direction` defaults to `"both"`, matching `neighbors` and `traverse`
(`outgoing`/`incoming` on request). At least one of `query`/`entity_ids` is required.
One embedding inference when `query` is used; zero for a pure `entity_ids` call.

| Param        | Type            | Required | Notes                                                                                 |
| ------------ | --------------- | -------- | ------------------------------------------------------------------------------------- |
| `query`      | string          | no\*     | Semantic anchor selection via hybrid search; adds anchors after `entity_ids`.         |
| `entity_ids` | array\<string\> | no\*     | Explicit anchor UUIDs/prefixes/slugs. Honored in full, never clamped by `limit`.      |
| `hops`       | integer         | no       | Expansion depth, clamped 0..=2 (default 1).                                           |
| `budget`     | integer         | no       | Output budget in Unicode scalars of compact JSON, clamped 256..=65536 (default 4096). |
| `relations`  | array\<string\> | no       | Edge-relation filter applied during expansion.                                        |
| `direction`  | string          | no       | `outgoing`\|`incoming`\|`both` (default `both`).                                      |
| `limit`      | integer         | no       | Max anchors from the `query` leg, clamped 1..=20 (default 5).                         |
| `fanout`     | integer         | no       | Max neighbors per expanded node per hop, clamped 1..=50 (default 10).                 |

\* at least one of `query`/`entity_ids` required.

Every number the caller supplies that the verb clamps is reported back beside the body, under its
own name: `requested_hops` / `effective_hops` / `hops_clamped`, and likewise for `budget`, `limit`
and `fanout`. A raise to a minimum counts as a clamp (`budget=1` reports `effective_budget: 256`,
`budget_clamped: true`). A number the caller did not supply is not reported; the default is not a
clamp.

```
request(ops="context(query=\"rotary position embedding\", hops=1, budget=4096)")
```

Response shape:

```json
{
  "anchors": [
    {
      "entity": { "id": "…", "name": "…", "kind": "concept", "description": "…", "properties": {} },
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
        }
      ]
    }
  ],
  "truncated": false,
  "dropped": { "anchors": 0, "neighbors": 0 }
}
```

### `query` — Assertive

GQL or SPARQL pattern matching (read-only). Write-shaped input (SPARQL
INSERT/DELETE/LOAD/WITH…DELETE, GQL/Cypher CREATE/DELETE/DETACH DELETE/SET/MERGE) is
rejected — use `create`/`update`/`link`/`merge`/`delete` to mutate the graph. A single canonical path may combine fixed steps with bounded variable-length segments.
The sum of variable-segment maximum hop counts must not exceed 10; fixed steps do not
contribute to that sum or to the returned traversal metrics. GQL string equality uses SQLite `COLLATE NOCASE`,
so `WHERE e.name = "LoRA"` matches both `LoRA` and ASCII case variants such as `lora`.
GQL results have a deterministic order. Ordinary queries retain identity or traversal
tie-breakers; grouped and `RETURN DISTINCT` results break ties by returned values,
without hidden identities or traversal metrics. When a response has `has_more: true`,
repeat the same query with `SKIP` set to its `next_offset`; keep `page_size` unchanged.
SPARQL `OFFSET` is not part of the supported dialect.

| Param       | Type    | Required | Notes                                                                     |
| ----------- | ------- | -------- | ------------------------------------------------------------------------- |
| `query`     | string  | yes      | GQL or SPARQL pattern string, read-only. GQL supports `SKIP n [LIMIT m]`. |
| `page_size` | integer | no       | Rows per call; minimum 1, default 500, clamped to hard cap 10,000.        |
| `limit`     | integer | no       | Deprecated alias for `page_size`; supplying both is an error.             |

```
request(ops="query(query=\"MATCH (c:concept)-[:extends]->(d:concept) RETURN c, d LIMIT 20\")")
```

For an exhaustive audit, omit query-text `LIMIT` so the server can report whether another
page exists. Query-text `LIMIT` counts rows after `SKIP`: `SKIP 10 LIMIT 3` returns up to
three rows starting at offset 10. An explicit `LIMIT` at or below `page_size` is a terminal
caller-chosen bound.

```text
request(ops="query(query=\"MATCH (a)-[r:depends_on]->(b) RETURN a, r, b\", page_size=500)")
# {"rows":[...],"offset":0,"page_size":500,"has_more":true,
#  "next_offset":500,"truncated":true,...}

request(ops="query(query=\"MATCH (a)-[r:depends_on]->(b) RETURN a, r, b SKIP 500\", page_size=500)")
```

`next_offset` is `offset + rows.length` and appears only on GQL pages with `has_more: true`.
`truncated` remains as a compatibility alias for `has_more`. Offset paging is stable while
the matched graph is unchanged; concurrent inserts or deletes can shift later pages.

### `propose` — Commissive

Create an event-sourced change proposal. Returns `{id, full_id, parent_id, status, proposer, title}`.
`full_id` and a non-null `parent_id` remain canonical 36-character UUIDs in Agent mode so
ancestry can be submitted again unchanged; `id` may be the ordinary 8-character Agent form.
Reuse the returned `full_id` as `parent_id` in a subsequent proposal request. The `changeset`
field has nested objects and cannot be expressed in function-call DSL form; use JSON form (whose
operations do not support `$prev`).

| Param         | Type            | Required | Notes                                                                                                                                                                                                                                                                                                                                                                                                                   |
| ------------- | --------------- | -------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `title`       | string          | yes      | Non-empty short title.                                                                                                                                                                                                                                                                                                                                                                                                  |
| `description` | string          | yes      | Non-empty full description.                                                                                                                                                                                                                                                                                                                                                                                             |
| `changeset`   | object          | yes      | Discriminated by `kind`: `add_entity`, `update_entity`, `add_edge`, `retire_edge`, `supersede_edge`, `add_note`, `merge_entities`, `supersede_entity`, `compound` (nested `steps`; one step only for now, and a compound with more than one step at any depth is refused). Every nested identifier is a full UUID; prefixes are rejected because resolution could miss, be ambiguous, or change stable proposal intent. |
| `reviewers`   | array\<string\> | no       | Actor IDs requested as reviewers.                                                                                                                                                                                                                                                                                                                                                                                       |
| `expiry`      | integer         | no       | Expiry timestamp, microseconds since epoch.                                                                                                                                                                                                                                                                                                                                                                             |
| `parent_id`   | uuid            | no       | Full UUID of the parent proposal. Prefixes are rejected because ancestry is an explicit stable reference; responses preserve it canonically.                                                                                                                                                                                                                                                                            |

`retire_edge` (`source`, `target`, `relation`) soft-deletes the live edge with that key when the
proposal is applied; `restore` on the edge's id brings it back. For a symmetric relation either
endpoint order names the edge, and an apply that finds no live edge fails without writing.
`supersede_edge` (`old`: `{source, target, relation}`, `new`: the `add_edge` fields) retires `old`
and adds `new` in one unit, both or neither; `new` must name a different edge than `old`.

```
request(ops="[{\"tool\":\"propose\",\"args\":{\"title\":\"Add GQE\",\"description\":\"Register the GQE concept\",\"changeset\":{\"kind\":\"add_entity\",\"entity\":{\"kind\":\"concept\",\"name\":\"GQE\"}}}}]")
```

### `review` — Declaration

Approve, reject, comment, or request changes on a proposal.

When approval immediately applies an embedding-bearing changeset, the response includes the
standard `warnings` advisory if that committed apply bounded any embedding input.

| Param      | Type   | Required | Notes                                              |
| ---------- | ------ | -------- | -------------------------------------------------- |
| `id`       | uuid   | yes      | Full UUID or 8-char short ID of the proposal.      |
| `decision` | string | yes      | `approve`\|`reject`\|`comment`\|`request_changes`. |
| `comment`  | string | no       | Reviewer comment.                                  |

```
request(ops="review(id=\"<proposal-id>\", decision=\"approve\")")
```

### `withdraw` — Commissive

Withdraw an open proposal (proposer-only).

| Param       | Type   | Required | Notes                                              |
| ----------- | ------ | -------- | -------------------------------------------------- |
| `id`        | uuid   | yes      | Full UUID or 8-char short ID of the open proposal. |
| `rationale` | string | no       | Reason for withdrawing.                            |

```
request(ops="withdraw(id=\"<proposal-id>\")")
```

### `apply_changeset` — Commissive

Apply one canonical change-set atomically. The complete NDJSON delta, its schema envelope plus at
most 2000 operations in source order, lands through one writer transaction and keeps the
identifiers its creates and links were staged with. Each operation's captured preimage is compared
with the live record immediately before that operation writes; the first refusal rolls back the
whole unit and names its operation index and field. Merge operations are refused before
preparation. Canonical properties replace the whole map. See
[the change-set apply reference](../../crates/khive-pack-kg/docs/api/apply-changeset.md).

| Param   | Type   | Required | Notes                                                                              |
| ------- | ------ | -------- | ---------------------------------------------------------------------------------- |
| `delta` | string | yes      | Complete NDJSON delta text including its schema envelope, at most 2000 operations. |

### `resolve` — Assertive

Resolve natural-language references to ids. Each ref in `refs` is resolved through:
(1) id-string passthrough (UUID or 8+ hex prefix) via the existing by-ID path; (2) this
actor's recently-referenced ring; (3) a case-sensitive exact match on an entity's name or on
an alias it holds;
(4) hybrid search over the namespace. Returns one of
`Resolved{id,confidence}` | `Ambiguous{candidates}` | `NotFound` per ref — never a
silent pick among close candidates. Read-only: performs no mutation.

A single stage-3 match through an alias adds `matched_alias` to the `Resolved` result. An entity
that matches by name and by alias counts once, and several matching entities return `Ambiguous`
over exactly that set.

A resolved id consumed by an entity merge follows the transitive `merged_into`
chain. Its result contains the live kept `id` and `redirected_from: [old_id, ...]`;
an unredirected result has no marker. `resolve` has no `include_deleted` option.
Cycles and overlong chains fail with `redirect cycle detected` and
`redirect chain too long`. The kept id is checked by the Gate before return.

| Param   | Type            | Required | Notes                                                                                                           |
| ------- | --------------- | -------- | --------------------------------------------------------------------------------------------------------------- |
| `refs`  | array\<string\> | yes      | Natural-language references to resolve (UUID, hex prefix, exact entity name or alias, or free text).            |
| `kind`  | string          | no       | Restricts the exact-name and hybrid-search stages to an entity kind. No effect on the id-string or ring stages. |
| `limit` | integer         | no       | Max candidates returned per ref from the stage 4 hybrid-search fallback. Default 5, max 20.                     |

```
request(ops="resolve(refs=[\"the old record\", \"<uuid>\"])")
```

### `whoami` — Assertive

Report the caller identity and namespace scope the runtime already resolved for this request,
plus the serving process's build identity. It takes no parameters and never returns tokens or
credentials: `{actor_id, actor_kind, unattributed, namespace, visible_namespaces, build: {version, revision}}`.

`build.version` is the package version; `build.revision` is the source revision shown by that
process's `kkernel --version`, including any `-dirty` suffix or the explicit `unstamped` fallback.
These compile-time values share the source used by `db_diagnostics().build`; diagnostics calls
the optional revision field `build_hash` and reports it as null for an unstamped build.
Use `whoami()` for a lightweight build-identity probe: its handler reads existing token state
and immutable build metadata without invoking database diagnostics or a checkpoint probe.

```
request(ops="whoami()")
```

### `scan` — Assertive

Report whether the secret gate would refuse a note body, without writing anything. Takes
`content` (required) plus optional `name` and `properties`, and runs the same checks in the same
order a note write runs before it stores: content, then name, then every string leaf of
properties. Returns `{would_refuse, detector, trigger, masked, location, message,
masked_preview: {content, name}}`. On a refusal `message` is the exact text the write would
have failed with, `location` names the field (`note.content`, `note.name`, `note.properties`)
and `masked` is the candidate as `first6...N`; on acceptance those fields are null.
`masked_preview` is the input through the canonical masker either way. Nothing is stored and
no event is emitted, so the verb is safe to call on a body you do not intend to keep.

```
request(ops="scan(content=\"api_key=sk-...\")")
```

### `db_diagnostics` — Assertive

Report reader/writer contention, graph-edge integrity, and WAL/checkpoint diagnostics for
all database files already opened by this server. The existing top-level fields still describe
main: build and process identity, checkpoint counters, a PASSIVE checkpoint probe, the `-wal`
sidecar file size, page-level database size composition, and a WAL-pin holder census.

| Parameter          | Type    | Default             | Meaning                                                                                                                                                                                                                                     |
| ------------------ | ------- | ------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `backend`          | string  | all opened backends | Inspect only the opened database serving this backend name. The top-level fields then describe that database. An unknown or not-yet-opened name is `invalid_input` listing the opened backends.                                             |
| `size_composition` | boolean | `true`              | Request exact `dbstat` composition for snapshots of at most 8,192 pages and 32 MiB. Larger snapshots are skipped with an explicit `size_composition_error`. `false` skips the walk regardless of size. `page_accounting` is still reported. |

All selected backends share the request's read deadline. The process that runs the request sets
it from its own environment (`KHIVE_REQUEST_READ_TIMEOUT_SECS`, default 30 seconds); for a running
daemon that is the daemon's environment, not the caller's. When the deadline arrives, the report
keeps the backends already inspected, every remaining entry has `diagnostics: null` and an `error`
starting with `not inspected: request deadline`, and the top-level `complete` is `false`.
Inspections reserve a tenth of the remaining time, at most two seconds, for settling work and
returning the partial report. This reserve does not guarantee delivery before the caller's
deadline: blocking filesystem or SQLite work can take longer to settle. `complete` is `true`
when every selected backend was reached; an unavailable composition section does not change
that backend-inspection meaning. A cancelled request still fails as a whole.

`databases` is an array with one entry per canonical database file (or distinct in-memory
pool), main first. Each entry has
`backend_names` (all configured names that share the file), canonical `path`, `diagnostics`
(the same field set as the existing top-level report), and `error`. Successful entries have
`error: null`; a failed inspection has `diagnostics: null` and an error string while other files
still report. If main itself fails, its error remains in the first entry and the root contains
only `databases` because there is no valid primary report to flatten. The list uses only pools
opened at startup; it does not open an unserved path or create a missing database file.

The top-level process-lifetime `note_search_ann_route_total` and
`note_search_fallback_route_total` counters distinguish warm-graph searches from
the exact sqlite-vec fallback. Unlike pool-scoped contention counters, these
totals do not reset when a database pool is reopened.

Every successful per-file report includes `process` alongside `build`:

```json
{
  "process": {
    "pid": 12345,
    "started_at": 1789272000,
    "started_at_unavailable_reason": null,
    "pool_generation": 1
  }
}
```

`pid` identifies the OS process serving this request. `started_at` is its OS-reported creation
time in whole Unix epoch seconds (UTC), including when the pool or the first diagnostics request
was created later. If that lookup is unsupported or unavailable, `started_at` is `null` and
`started_at_unavailable_reason` is nonempty and names the platform limitation; a missing or empty
reason with a null start time is a producer defect. Request time and zero are never used as
fallback timestamps. Compare PID and available start time together when distinguishing process
restarts: PIDs can be reused, and two processes can start within the same second.

`pool_generation` starts at 1 in each process and increments whenever the main pool is
reconstructed. Additional handles to the same pool and secondary-pool construction do not
advance it. The root reader and writer counters belong to main; compare
`(pid, started_at, pool_generation)` to identify its counter window. Within `databases`, reader
and writer counters belong to the entry's pool. A secondary pool can be reconstructed without
advancing the main `pool_generation`; its canonical `path` and process identity also stay the
same. The report has no per-secondary generation field, so it cannot identify that
reconstruction directly. A decrease in a cumulative secondary-pool counter indicates a new
observation window. Checkpoint counters and audit failure
counters remain process-global. Point-in-time gauges and
consecutive-failure counts can also decrease during normal operation.

`reader_contention` is scoped to the main `ConnectionPool` and resets only when that pool is
reconstructed. `reader_admission_capacity` and `available_reader_admission_slots` are the
configured total budget and its point-in-time availability; pooled reads and the explicit
raw-SQL deferred-transaction exception share it. `reader_acquisitions` is the sum of
`pooled_reader_checkouts` and request-path `standalone_reader_opens`, while
`infrastructure_standalone_reader_opens` is deliberately separate. Ordinary file-backed reads
must leave `standalone_reader_opens` flat. `reader_checkout_timeouts` counts admission waits that
exhausted `KHIVE_CHECKOUT_TIMEOUT_SECS` before work began, not cooperative request cancellation.
`reader_busy_timeouts` counts queries on an already checked-out pooled reader that SQLite refused
with `SQLITE_BUSY` after the busy timeout (`KHIVE_BUSY_TIMEOUT_SECS`) elapsed; it is disjoint from
`reader_checkout_timeouts` and excludes writer refusals.
`active_pooled_reader_checkouts`, `peak_active_pooled_reader_checkouts`,
`completed_pooled_reader_checkouts`, and `max_completed_reader_hold_micros` expose concurrency
and lifecycle evidence, including reset/replacement before reuse. `reader_discards` counts each
dedicated reader discarded on return once, including failed replacements but excluding shutdown.
Discard causes are age/use limits, reset/health failures, or an explicitly non-reusable lease;
the shared in-memory connection is never recycled. `reader_replacement_open_failures` counts
replacement opens that failed, permanently shrinking the physical pool below `max_readers`;
each failure also logs at `warn`. Age/use expiry occurs on return after
`KHIVE_READER_MAX_AGE_SECS` (default 300) or more than `KHIVE_READER_MAX_OPS` checkouts
(default 5000). The replacement opens before the slot is reused.

The timeout setting applies to each admission attempt. A verb that issues several sequential
reads can spend more than one configured timeout in total wall time, but each attempt is bounded
and saturation never falls back to opening a standalone connection.

`writer_contention` contains counters captured once per request:
`writer_acquisitions` is the total of `pooled_writer_acquisitions`,
`standalone_writer_acquisitions`, and `writer_task_acquisitions`. The first counts successful
finite-wait main-pool mutex checkouts, the second counts successful per-operation file-backed
standalone writer opens, and the third counts dequeued writer-task requests that acquired its
dedicated connection (or successfully completed `BEGIN IMMEDIATE`).
`writer_acquisition_timeouts` remains specific to the finite-wait main-pool mutex before SQLite
executes; SQLite `BEGIN`/statement failures are separate stages.
`writer_lease_timeouts` counts writes refused because another writer held the volume lease past
the guard deadline; the caller receives `CapacityUnavailable` with phase `lock`, and the
writer-timeout sink records a `timeout` row with `site` `volume_lease` and `phase` `lock`. Every
writer class takes the lease before its connection, so same-volume writer contention lands in this
counter rather than in `writer_acquisition_timeouts`. The effective writer wait bound under
contention is the guard deadline for the lease, then `checkout_timeout` for the pool mutex:
`configured_guard_deadline_ms` (null when the pool takes no lease), `configured_checkout_timeout_ms`
and their sum `effective_writer_wait_bound_ms` report it, so a 50 ms `checkout_timeout` that waits
about 2 s is the documented shape.
`direct_writer_busy_refusals` counts instrumented direct typed-store and SQL executions
whose final returned error retains SQLite's primary `SQLITE_BUSY` code, once per operation
after the busy handler. It includes legacy pool-mutex writes, standalone writes, and direct
transaction/maintenance requests. It excludes `SQLITE_LOCKED`, successful or absorbed failures,
reader queries, writer-task requests, pool admission/checkouts, connection opens, infrastructure
probes, and uninstrumented raw connection escapes. Unknown outcomes without a retained final
BUSY cause do not increment it. It is a process-local counter owned by each physical pool;
secondary databases report their own pool's count. Ordinary writer methods count their own final
operation; a manual atomic unit counts its final unit error once, excluding absorbed inner failures
and rollback cleanup. Observation inspects at most 32 preserved error-source nodes,
counting the returned StorageError as node one, and makes at most 32 source calls.
It descends through preserved storage wrappers; a cycle or exhausted budget without
positive BUSY evidence contributes zero. An individual source call may itself not return.
The existing wrapped COMMIT failure retains only Pool message text, so its discarded
SQLite code is deliberately undercounted (+0). Existing error and retry semantics are unchanged.
`writer_task_begin_busy` counts every busy/locked `BEGIN IMMEDIATE` refusal, matching its
pre-retry meaning: a nonzero value reflects total contention regardless of retry policy.
`writer_task_begin_busy_absorbed` is a subset of it — refusals a bounded pre-execution retry
absorbed before the request closure ran, so the caller never observed them. A refusal not
absorbed by a retry also surfaces to the caller as the typed, retryable `writer_task_begin_busy`
stage. The request closure is never retried. `audit_append_failures` counts
process-wide best-effort audit appends whose storage error was logged and swallowed —
pure-observability rows only. An obligation-bearing row's commit failure (a dispatch outcome, an
unknown-verb row, a `git.digest` receipt, or a gate denial's own audit row) is never counted here:
it instead fails the dispatch that produced it directly, or — for a denial whose dispatch already
fails independent of the row — is tracked by `audit_obligation_append_failures`. `audit_append_failures`
and `audit_batch_flush_failures` are therefore disjoint for that case; summing them does not
double-count an obligation-bearing generation failure. Zero-wait
checkpoint skips, the diagnostics probe connection, the writer task's one-time lifetime
connection, and the checkpoint task's dedicated long-lived connection (opened once at startup
and reused across ticks) do not inflate the write-traffic acquisition total.

`audit_obligation_append_failures` counts process-wide failed obligation-bearing audit
submissions, including audit failures for already-denied calls. It is separate from swallowed
best-effort failures. One failed batch generation can contain several such submissions, so
do not sum it with `audit_batch_flush_failures` as if those were disjoint failures. Runtime
diagnostics supplies the count even without an audit-batch control handle; direct `khive-db`
collectors return `null` plus `audit_obligation_append_failures_unavailable_reason`.

Audit obligations attach to gate denials, dispatch success/failure outcomes, unknown-verb
attempts, and `git.digest` receipts. This preserves the link between a caller-visible outcome
and its durable audit; `whoami` and `comm.heartbeat` have no exemption from outcome audit
commit failure. A configured sink failure can therefore refuse identity and liveness calls
too. Config-lock rows, recall telemetry, and gate-unavailable observability are best-effort.
The existing bounded queue-admission degradation rules are separate from a sink commit
failure and do not change these producer classes. This counter adds visibility without
changing the fail-closed policy or making diagnostics independent of its own configured audit
sink. Channel startup reports a failed quarantine-readiness check with the actual cause; an
audit error on that check does not by itself prove quarantine blob storage is unavailable.

`writer_task_request_failures` counts dequeued writer-task requests whose processing at the
writer seam terminated in error, regardless of the specific terminal state; a request that never
reached the seam because an earlier request already closed the queue does not count.
`writer_task_side_effects_unknown` is the subset of those failures whose terminal state left the
request's side effects unprovable. Both are populated directly by `khive-db` and are therefore
identical for a runtime caller and a direct `khive-db` caller — unlike the `audit_*` fields below,
neither is ever `null`.

`audit_batch_flush_failures`, `audit_degraded_rows`, and `audit_degraded` are additive fields
supplied by the runtime's audit-batch control once one is registered: accepted batch generations
that reached a terminal non-commit outcome after retry, pure-observability rows released without a
commit, and a monotonic process-lifetime degradation flag that either of the first two sets,
respectively. Each carries a matching
`_unavailable_reason` field and reports `null` — never a fabricated `0`/`false` — for a direct
`khive-db` caller or a runtime with no audit-batch control registered.

`checkpoint_counters` reports checkpoint pressure without making its telemetry another source of
WAL pressure. `checkpoint_pressure_elevated_ticks` and the episode start/recovery totals are
in-memory observations; `checkpoint_lifecycle_append_attempts`, append failures, and handoff drops
describe actual persistence work. The checkpoint task appends only episode elevation and recovery
transitions, so sustained pressure does not produce one primary-store write per checkpoint tick.

A finite-wait pooled checkout failure retains its compatibility display text in `message`, but
the MCP error is a stable object rather than a string:

```json
{
  "kind": "unavailable",
  "code": "writer_pool_checkout_timeout",
  "stage": "writer_pool_checkout_timeout",
  "message": "storage: ... timed out ... waiting for sqlite writer connection",
  "timeout_ms": 5000,
  "capability": "notes",
  "operation": "append_note"
}
```

`capability` and `operation` are `null` when the typed SQLite error reaches runtime directly
rather than through a storage capability wrapper. Callers should branch on `code` or `stage`,
never on `message`.

The PASSIVE probe may backfill WAL frames into the database — that is normal checkpoint
I/O and is what the reported `checkpointed_frames` counts. It never changes logical
state, never escalates to TRUNCATE, never creates a missing database file, and never
deletes WAL-pin sidecar evidence. `wal_pin.status` reports `complete`, `degraded`, or
`unavailable`; its tagged `census.status` is independently `complete`, `incomplete`, or
`unavailable`. An incomplete OS walk retains partial PID evidence but states why additional
holders cannot be ruled out. The legacy sibling booleans and PID arrays remain for compatibility.
The holder census is reconciled with a separate, bounded, read-only sidecar pass. A complete census
and conclusive sidecar walk can therefore produce `wal_pin.status: "complete"`; truncated walks,
unknown sidecar identities, and OS-confirmed holders missing sidecar evidence degrade explicitly.
`sidecar_listing_truncated` and `sidecar_entries_cleanup_would_reap` are measured by that pass. The
latter is a forecast: diagnostics never performs the cleanup it reports.

`size_composition` accounts SQLite pages by individual table or index using aggregate `dbstat`.
Before starting that walk, the collector reads page accounting in an explicit read transaction
and admits only snapshots with at most **8,192 pages AND 32 MiB**
(`page_count * page_size_bytes`, checked for overflow). The accounting and admitted walk use
the same snapshot; the transaction ends before subsequent sections. Above either limit,
`size_composition` is absent and `size_composition_error` reports the observed page count,
page size, byte size, and both limits. Unavailable or invalid page metadata also prevents the
walk. Other diagnostic sections and available page accounting remain in the report.

These limits are a footprint policy, not a latency guarantee. This collector does not provide
exact per-object composition for stores above the limits, even when `size_composition=true`.
The policy does not bound the separate PASSIVE checkpoint, graph integrity or holder census.

For admitted snapshots, the report contains page/freelist/accounted/unaccounted byte totals plus operational class totals
for ordinary row tables, indexes, FTS storage, vector storage, mixed row-and-embedding tables, and
SQLite internal objects. A table that stores both ordinary columns and an `embedding BLOB` is kept
in `mixed_embedding_bytes`: SQLite cannot attribute bytes within a shared page to one column, so
the field is an upper bound for the embedding-bearing table, not a fabricated pure-vector byte
count. Object detail is deterministic and capped at 4,096 rows; `objects_truncated` and
`objects_omitted` make cap pressure explicit while the aggregate class totals still cover every
object returned by `dbstat`. `size_composition_error` explains an unavailable report, including
one skipped with `size_composition=false`.

`page_accounting` reports `page_size_bytes`, `page_count`, and `freelist_pages` from three pragma
reads, so its cost does not grow with the file. Frames still in the WAL are counted.
`freelist_pages` is the number of pages later writes can reuse that stay in the file until a
`VACUUM`. It is present on every file-backed report whether or not `size_composition` was
collected; `page_accounting_error` explains an unavailable value.

`graph_edge_integrity` reports `duplicate_edge_id_groups`, `graph_edges_rows`,
`graph_edges_seq_rows`, and `pre_v14_duplicate_edge_state_detected`. A non-zero duplicate group
count is the legacy cross-namespace duplicate-ID state that can make a multi-namespace edge cursor
walk lossy. The two row counts are raw evidence, not a parity verdict: list-sequence rows
intentionally survive hard deletion, so the ledger can legitimately contain more rows than the
live edge table. `live_entities_carrying_merged_into` counts entity rows across all namespaces
that are live while still carrying `merged_into`, the state an earlier restore left behind before
restore refused merge tombstones; `restore` names such a row as `live_merged_entity` instead of
reporting it already live, and this count is where an operator finds the rest.
`graph_edge_integrity_error` explains a missing integrity section.

The handler additionally annotates `graph_edge_integrity` with four derived fields:
`graph_edges_rows_scope` (`{"namespaces": "all", "rows": "live_and_soft_deleted"}`),
`graph_edges_seq_rows_scope` (`{"namespaces": "all", "rows":
"inserted_ids_retained_after_hard_delete"}`), `graph_edges_seq_minus_graph_edges` (the signed
ledger delta), and `graph_edges_seq_relationship` — one of
`ledger_ahead_consistent_with_hard_deletes`, `equal`,
`ledger_behind_pre_v14_duplicate_edge_state` (a negative delta while the report flags the pre-V14
duplicate-edge state), or `ledger_behind_unexpected` (a negative delta with no known legacy
explanation).
Sections that cannot be collected (in-memory backend, missing file, unsupported platform) carry
explicit reasons rather than being silently omitted.

```
request(ops="db_diagnostics()")
```

### `verbs` — Assertive

List all MCP-callable verbs registered on this server. Internal subhandlers are
excluded.

| Param      | Type   | Required | Notes                                                                                                                                 |
| ---------- | ------ | -------- | ------------------------------------------------------------------------------------------------------------------------------------- |
| `category` | string | no       | Filter: `Assertive`\|`Commissive`\|`Declaration`\|`Directive`.                                                                        |
| `pack`     | string | no       | Filter by pack name (`kg`, `gtd`, `memory`, `brain`, `comm`, `schedule`, `knowledge`, `session`, `git`, `code`, `workspace`, `blob`). |

```
request(ops="verbs()")
```

The result includes the filtered `verbs` array and `total`, plus an unfiltered
`pack_counts` object for every loaded pack. Zero-verb packs remain present in
`pack_counts`, so callers can distinguish an ontology-only pack from one that
was not loaded.

---

## `gtd` pack — 9 verbs

GTD task lifecycle over notes (`kind="task"`). Optional; load with
`KHIVE_PACKS=kg,gtd`.

### `gtd.assign` — Directive

Create a GTD task (note with `kind=task`).

| Param               | Type            | Required | Notes                                                                                                                                                                |
| ------------------- | --------------- | -------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `title`             | string          | yes      | Task title.                                                                                                                                                          |
| `status`            | string          | no       | `inbox`\|`next`\|`waiting`\|`someday`\|`active` (default `inbox`). Aliases: `todo`=inbox, `in_progress`=active, `blocked`=waiting, `later`=someday, `finished`=done. |
| `priority`          | string          | no       | `p0`\|`p1`\|`p2`\|`p3` (default `p2`).                                                                                                                               |
| `assignee`          | string          | no       | Assignee identifier.                                                                                                                                                 |
| `due`               | string          | no       | ISO-8601 due date.                                                                                                                                                   |
| `revisit_at`        | string          | no       | Timezone-bearing RFC 3339 revisit instant, supported for `waiting` and `someday`.                                                                                    |
| `depends_on`        | array\<uuid\>   | no       | Blocking task complete UUIDs or unique 8+ hex prefixes resolved in the caller's primary namespace.                                                                   |
| `context_entity_id` | uuid            | no       | Full UUID of a related KG entity. Prefixes are rejected because the stored relationship is an explicit stable reference; Agent responses preserve it canonically.    |
| `tags`              | array\<string\> | no       | Tag list.                                                                                                                                                            |
| `idempotency_key`   | string          | no       | Key scoped to the caller's namespace, at most 512 UTF-8 bytes, no NUL. See the replay rule below.                                                                    |
| `properties`        | object          | no       | Further task properties, written with the task. A field this verb takes as a parameter, or a reserved key, is refused there.                                         |

With `idempotency_key`, a replay whose content and revisit instant match the stored task, and
whose `properties` carry the values stored for them, returns it with `replayed=true` and records
no new dependency edges. A difference under the same
key is refused with the conflict error `idempotency_key_conflict`; its details carry `reason`,
`key` and `existing_id` (the task that holds the key).

```
request(ops="gtd.assign(title=\"Ship API reference\", priority=\"p1\", assignee=\"agent:docs\")")
```

### `gtd.next` — Assertive

List actionable tasks (status `next` or `active`) by priority. By default, tasks with
unfinished or structurally broken dependencies are omitted.

| Param             | Type            | Required | Notes                                                                                                                       |
| ----------------- | --------------- | -------- | --------------------------------------------------------------------------------------------------------------------------- |
| `limit`           | integer         | no       | Default 10.                                                                                                                 |
| `assignee`        | string          | no       | Filter to this assignee.                                                                                                    |
| `include_blocked` | boolean         | no       | Include blocked/broken candidates after ready work for diagnosis (default false).                                           |
| `fields`          | array of string | no       | Nonempty selection of row fields. Omission or null keeps ordinary rows.                                                     |
| `paged`           | boolean         | no       | Return the `items`, `has_more` and `next_offset` envelope.                                                                  |
| `include_total`   | boolean         | no       | Requires `paged=true`. Add the number of eligible tasks before offset and limit. Counting can require visiting all matches. |
| `offset`          | integer         | no       | Beginning position in the final priority order. Requires `paged=true`; defaults to zero.                                    |

`fields` selects only row fields, preserving the normal result shape. See
[task field names](../../crates/khive-pack-gtd/docs/api/task-query.md#select-task-fields).

A terminal opted-in page has `has_more: false` and `next_offset: null`. Continue
with the returned offset and the same filters. Dependencies are filtered before
paging and the 20,000-candidate bound still applies.

```
request(ops="gtd.next(assignee=\"agent:docs\", limit=10)")
```

### `gtd.complete` — Declaration

Mark a task done (or cancelled) with an optional result note.
Every non-terminal GTD state may move directly to either terminal state. Successful
state changes include `audit_persisted`; `false` means the task committed but the
best-effort lifecycle-audit append failed.

| Param    | Type   | Required | Notes                                             |
| -------- | ------ | -------- | ------------------------------------------------- |
| `id`     | uuid   | yes      | Task to complete.                                 |
| `result` | string | no       | Completion note.                                  |
| `status` | string | no       | Terminal status: `done` (default) or `cancelled`. |

```
request(ops="gtd.complete(id=\"<task-id>\", result=\"shipped in PR #600\")")
```

### `gtd.tasks` — Assertive

List tasks filtered by status, assignee, priority, tags, context and duplicate reference.
With neither `status` nor `duplicate_of`, the default selects open statuses and the
legacy missing/non-text `inbox` fallback, excluding terminal and unrecognized statuses.

Each task reports `dependency_state` (`ready`, `blocked`, or `broken`), `actionable`,
and a `blocked_by` array whose entries carry a `state` of `pending`, `cancelled`,
`soft_deleted`, `missing`, `invalid`, `different_namespace`, or `wrong_kind`.

| Param               | Type            | Required | Notes                                                                                                                                          |
| ------------------- | --------------- | -------- | ---------------------------------------------------------------------------------------------------------------------------------------------- |
| `status`            | string          | no       | `inbox`\|`next`\|`waiting`\|`someday`\|`active`\|`done`\|`cancelled` (aliases as in `gtd.assign`).                                             |
| `assignee`          | string          | no       | Filter by assignee.                                                                                                                            |
| `priority`          | string          | no       | `p0`\|`p1`\|`p2`\|`p3`.                                                                                                                        |
| `tags`              | array\<string\> | no       | SQLite `NOCASE` membership (ASCII case-insensitive). Omitted, null or empty adds no restriction.                                               |
| `tag_mode`          | string          | no       | `any` (default, including null) or `all`; with no tags, either adds no restriction.                                                            |
| `context_entity_id` | uuid            | no       | Full UUID only; compares its canonical spelling with the stored context reference, without an entity lookup. Omitted/null adds no restriction. |
| `duplicate_of`      | uuid            | no       | Kept task UUID or unique 8+ hex prefix. Defaults to `status="cancelled"` when status is omitted; an explicit status overrides that default.    |
| `limit`             | integer         | no       | Default 50; clamped to 1–200. A requested zero selects one row without an upper-limit clamp report.                                            |
| `revisit_due`       | boolean         | no       | Select live waiting and someday tasks with valid revisit dates at or before the UTC instant captured for this request.                         |
| `offset`            | integer         | no       | Default 0. Advance by the number of returned tasks, keeping the same filters.                                                                  |
| `paged`             | boolean         | no       | Return the `items`, `has_more` and `next_offset` envelope.                                                                                     |
| `include_total`     | boolean         | no       | Requires `paged=true`. Add the number of eligible tasks before offset and limit. Counting can require visiting all matches.                    |
| `fields`            | array of string | no       | Nonempty selection of row fields. Omission or null keeps ordinary rows.                                                                        |

`fields` selects from the [closed task field list](../../crates/khive-pack-gtd/docs/api/task-query.md#select-task-fields).
It preserves the page metadata and controls which row fields a chain can read.

Filters apply before pagination in stable `created_at DESC, id ASC` order. See
[task-query.md](../../crates/khive-pack-gtd/docs/api/task-query.md) for filter,
namespace, retained-reference and dependency semantics.

Without `paged=true`, an incomplete page returns `{tasks: [...], has_more: true}`. An exhausted ordinary
page returns an array, even when it is exactly full. A limit above 200 produces an
object with `tasks`, `requested_limit`, `effective_limit` and `limit_clamped: true`;
it includes `has_more: true` only if another matching row exists. An empty default
page may instead include `filter_excluded` and `hint` when a matching task was
excluded by status. No `has_more: false` field is added.

For that default mode, accept either a bare array or an object's `tasks` array, and continue when
`has_more` is true. An object or a full page alone does not establish continuation.
Successive offset pages use separate snapshots; concurrent changes can shift later
pages. Blocked and broken tasks remain in the page with their diagnostics.

With `paged=true`, an empty page still returns `items: []`. A terminal page
carries `has_more: false` and `next_offset: null`. Follow `next_offset` when
`has_more` is true. The same clamp and default-filter notes still apply.

```
request(ops="gtd.tasks(status=\"active\", assignee=\"agent:docs\")")
```

### `gtd.transition` — Declaration

Explicit GTD status transition with lifecycle validation.

| Param              | Type           | Required | Notes                                                                                                                       |
| ------------------ | -------------- | -------- | --------------------------------------------------------------------------------------------------------------------------- |
| `id`               | uuid           | yes      | Task to transition.                                                                                                         |
| `status`           | string         | yes      | Target status (same set/aliases as above).                                                                                  |
| `note`             | string         | no       | Note attached to the transition.                                                                                            |
| `expected_version` | integer        | no       | Version the caller read; stale is refused.                                                                                  |
| `revisit_at`       | string or null | no       | Set a date on a real transition into a parked status, or clear it with null. Omission preserves it between parked statuses. |

With `expected_version`, a task now at another version is refused with
`reason=version_conflict` and `expected_version`/`current_version` in the details, and nothing is
written. A status change advances `version` by one.

If the task already has the requested status, a standalone call returns `transitioned=false`,
matching `from` and `to`, `reason: "already in target status"` and the resulting `version`.
An omitted, null, empty or whitespace-only `note` writes nothing, preserves the version and
returns `note_recorded=false`.

A nonblank `note` replaces `properties.transition_note` and updates `updated_at`.
The version advances by one. Status and transition history stay unchanged. The reply includes
`note_recorded=true` and `audit_persisted`. If the separate audit append fails,
`audit_persisted=false` and the annotation remains committed.

Atomic v1 refuses a nonblank same-status note during preparation. Omit the note to make a
guarded read assertion, or send the annotation outside the atomic batch.

```
request(ops="gtd.transition(id=\"<task-id>\", status=\"active\")")
```

### `gtd.revisit` — Declaration

Set or clear `revisit_at` while a task is in `waiting` or `someday`.
The task remains in its current status. The writer checks the supplied
parked status and the resolved task revision. An equal date succeeds
without a write.

| Param             | Type           | Required | Notes                                                           |
| ----------------- | -------------- | -------- | --------------------------------------------------------------- |
| `id`              | uuid           | yes      | Full UUID or unique 8+ character hex prefix.                    |
| `expected_status` | string         | yes      | The parked status you observed, `waiting` or `someday`.         |
| `revisit_at`      | string or null | yes      | A timezone-bearing RFC 3339 instant, or null to clear the date. |

The receipt identifies the task and resulting date, with `changed` indicating
whether the date was written. See [revisit dates](../../crates/khive-pack-gtd/docs/api/task-query.md#parked-task-revisit-dates).

### `gtd.census` — Assertive

Read-only count of live task timestamps by raw numeric magnitude, for `created_at` and
`properties.archived_at`. Every bucket (`null`, `nonnumeric`, `epoch_zero`, 10-, 13- and
16-digit magnitudes, `other`) is returned, zeros included. No unit is inferred and nothing is
repaired; `created_at_gt_archived_at_raw` compares raw numbers and is not temporal ordering.
See [task-timestamp-census.md](../../crates/khive-pack-gtd/docs/api/task-timestamp-census.md).

| Param       | Type   | Required | Notes                                       |
| ----------- | ------ | -------- | ------------------------------------------- |
| `namespace` | string | no       | Count one visible namespace instead of all. |

```
request(ops="gtd.census()")
```

### `gtd.counts` — Assertive

Read-only count of one assignee's live tasks by status, without task bodies. `by_status` has an
entry for every task status, zeros included; `open` sums the non-terminal statuses and `total`
sums all of them. A task whose stored status is absent or not text counts as `inbox`, as
`gtd.tasks` reads it. With `tag`, the reply adds `{name, open, rows, truncated}`: the assignee's
open tasks carrying exactly that tag, each row only id, title, status, priority and updated_at,
ordered by priority and then oldest update, at most `limit`; `truncated` is true exactly when
`open` exceeds the rows returned.

| Param             | Type    | Required | Notes                                                                                                            |
| ----------------- | ------- | -------- | ---------------------------------------------------------------------------------------------------------------- |
| `assignee`        | string  | yes      | Exact stored assignee, as in `gtd.tasks`.                                                                        |
| `tag`             | string  | no       | Exact tag; adds the tag block. Empty string is rejected.                                                         |
| `limit`           | integer | no       | Tag rows, default 50, 1..=200; out of range is rejected.                                                         |
| `include_revisit` | boolean | no       | Add a `revisit` object with `with_date` and `without_date` counts for each parked status from the same snapshot. |

```
request(ops='gtd.counts(assignee="agent:alice", tag="sprint:12")')
```

### `gtd.repair` — Declaration

Preview explicit corrections to task `created_at`, `updated_at`, or a noncanonical text
status. Pass 1–100 distinct full task IDs in `items`, with each changed field's exact
stored JSON source under `observed` and its proposed replacement under `value`.
The default `apply=false` changes nothing. With `apply=true`, each accepted row and
its mandatory lifecycle-audit entry commit together; timestamp units are never
inferred. See [explicit historical task repair](../../crates/khive-pack-gtd/docs/api/task-repair.md)
for the request shape, refusal reasons, and preserved evidence.

---

## `memory` pack — 7 verbs

Salience- and decay-weighted memory notes. Optional; load with
`KHIVE_PACKS=kg,memory`.

### `memory.remember` — Commissive

Create a memory note with salience and decay.

When an embedding is written, recall can include the new vector immediately
through its fresh-tail exact scan; a process able to build indexes can update the
index in the background. Immediate vector visibility is not guaranteed:
the scan may be disabled or unavailable, and without a serving index it covers
only a bounded recent tail. Ranking and result limits still determine whether a
visible candidate is returned.

| Param             | Type   | Required | Notes                                                                                                                                 |
| ----------------- | ------ | -------- | ------------------------------------------------------------------------------------------------------------------------------------- |
| `content`         | string | yes      | Memory content.                                                                                                                       |
| `salience`        | number | no       | 0.0–1.0. Type-differentiated default: episodic=0.3, semantic=0.5.                                                                     |
| `decay_factor`    | number | no       | >= 0. Type-differentiated default: episodic=0.02 (~35d half-life), semantic=0.005 (~139d half-life). Higher = faster decay.           |
| `memory_type`     | string | no       | `episodic`\|`semantic` (default `episodic`); no other values accepted.                                                                |
| `source_id`       | string | no       | UUID or 8-char short ID of the entity/note this memory annotates.                                                                     |
| `embedding_model` | string | no       | Registered model name; defaults to pack config.                                                                                       |
| `tags`            | array  | no       | Stored in `properties.tags`.                                                                                                          |
| `properties`      | object | no       | Structured fields stored beside `memory_type` and `tags` and returned on recall hits. Rules below.                                    |
| `namespace`       | string | no       | Write namespace override. Default: caller's actor namespace (anonymous: `local`).                                                     |
| `idempotency_key` | string | no       | Key scoped to the write namespace, at most 512 UTF-8 bytes, no NUL; the legacy spelling `key` is accepted. See the replay rule below. |

`properties` is a JSON object of at most 32 keys. A key is 1-64 characters, a lowercase ASCII letter first,
then lowercase letters, digits or `_`; the keys `memory_type`, `tags`, `attribution` and `supersedes` are reserved, and the refusal names the replacement for each (listed under [Reserved properties](memory.md#reserved-properties)). A value is a
string, a finite number, a boolean or an array of strings. The serialized object is at most 8192 bytes. An
object that breaks a rule is refused with an invalid-input error naming the key and the rule, never
truncated.

Without `namespace`, both memory types are written to the caller's actor namespace. A caller with
no actor (anonymous) writes to `local`; every memory it writes, with or without `namespace`, is flagged
with `attribution: "unresolved"` in its properties and in the response, and attributed writes carry no
`attribution` key.

With `idempotency_key`, a replay whose content matches the stored memory returns the original
memory with `replayed=true`. Different content under the same key is refused with the conflict
error `idempotency_key_conflict`; its details carry `reason`, `key` and `existing_id` (the memory
that holds the key).

```
request(ops="memory.remember(content=\"ADR-016 fixes the DSL grammar\", salience=0.7, memory_type=\"semantic\")")
```

### `memory.recall` — Assertive

Recall memory notes with decay-aware hybrid ranking. Each hit carries resolved
(read-model) values — `memory_type` defaults to `episodic` when unset; `salience` and
`decay_factor` reflect the effective defaults used for ranking.

| Param                   | Type            | Required | Notes                                                                                                                              |
| ----------------------- | --------------- | -------- | ---------------------------------------------------------------------------------------------------------------------------------- |
| `query`                 | string          | yes      | Semantic recall query.                                                                                                             |
| `limit`                 | integer         | no       | Default 10.                                                                                                                        |
| `top_k`                 | integer         | no       | Overrides `limit` (max 100).                                                                                                       |
| `min_score`             | number          | no       | Floor on `rank_score`; see below. Typical production floor 0.3–0.7.                                                                |
| `score_floor`           | number          | no       | Alias for `min_score`.                                                                                                             |
| `min_salience`          | number          | no       | Salience floor.                                                                                                                    |
| `memory_type`           | string          | no       | Filter to this type.                                                                                                               |
| `fusion_strategy`       | string          | no       | `rrf`\|`weighted`\|`union`\|`vector_only`\|`keyword_only`. Omitted: `[memory] fusion_strategy` from the config if set, else `rrf`. |
| `embedding_model`       | string          | no       | Registered model name; defaults to pack config.                                                                                    |
| `include_breakdown`     | bool            | no       | Include per-component score breakdown; see below.                                                                                  |
| `include_timings`       | bool            | no       | Return per-stage retrieval timings; see below.                                                                                     |
| `include_result_status` | bool            | no       | Return an object with `results` and `limit_truncated`. Default false.                                                              |
| `entity_names`          | array           | no       | Names to boost; matches get a 1.3x multiplier.                                                                                     |
| `full_content`          | bool            | no       | Default true; false truncates content to 200 chars.                                                                                |
| `tags`                  | array           | no       | Filter by `properties.tags`.                                                                                                       |
| `tag_mode`              | string          | no       | `any` (default, OR) or `all` (AND).                                                                                                |
| `prefer_tags`           | array           | no       | Memories with any of these tags rank first; others fill the rest.                                                                  |
| `namespace`             | string          | no       | Exact-match read scope; absent uses the caller's visible namespace set.                                                            |
| `label`                 | string          | no       | Caller tag stored on the `RecallExecuted` event; see below.                                                                        |
| `fields`                | array of string | no       | Nonempty selection of row fields. Omission or null keeps ordinary rows.                                                            |

`fields` selects from the [closed recall field list](../../crates/khive-pack-memory/docs/api/recall-pipeline.md#row-projection-and-presentation).
Projection preserves actual row diagnostics `degraded`, `degraded_reason` and
`truncated`; a healthy complete hit acquires no diagnostic fields. Outer
diagnostics and bookkeeping use the same records and shape.

`label` names the purpose of a recall (for example `hook` or `wake`) so a caller can
count its recalls by purpose with `brain.event_counts`. It does not change ranking or
results. It must be 1 to 128 characters with no control characters and no leading or
trailing whitespace; anything else is refused before the recall runs.

Each result carries `namespace` (where the memory is stored), `tags` (`[]` when none) and
`properties` (the stored object, including `memory_type` and `tags`; `{}` when none).
Each result carries `serve_attribution` (`profile`, `unattributed`, or
`unspecified`). `profile` also carries `served_by_profile_id`; `unattributed`
means a selected profile record was unreadable and downstream feedback must not
fall back to a current binding/default.
Default Agent JSON displays `id`, canonical `full_id`, `content`, `name`
(null for unnamed records), `score`, actual serving diagnostics and any
requested source or breakdown evidence. Human and Verbose JSON keep the full
row, including the ranking and attribution fields above. `auto` and `table`
retain their view reductions. A selected `full_id` survives every format and
can be passed directly to `memory.feedback(id=...)`.

`keyword_only` runs only the full-text search: the query is not embedded and the
vector index is not searched, so such a recall never reports `degraded`.
`vector_only` runs only the vector search.

`min_score` and `score_floor` filter `rank_score`, the ranking score, not `score`. `rank_score` is the weighted
relevance, salience and temporal composite under the configured default weights, multiplied by the per-entity posterior
term (bounded to 0.85 to 1.15) when a profile serves the request, and by the serving profile's `local_factor` for rows in
the `local` namespace. Under a profile with a factor, `local` rows' `rank_score` is scaled by it; rows of every other
namespace are not. `score` stays the absolute relevance in [0, 1] and is taken before the factor.

With `include_breakdown=true` each hit's `breakdown` reports `relevance` (the value the ranking composite received,
after the calibrated normalization and with no further scaling), `fused_score` (the fused score before that
normalization) and `composite` (`relevance_term`, `temporal_boost`, `salience_boost` and `adjustment_factor`, the
factors of the multiplicative composite that ranks the hit; with no `reranker_weights` their product is
`pre_entity_score`, and `adjustment_factor` is `null` when the other three do not multiply to a positive number). The
additive `weighted` contributions and the `temporal` and `salience_decayed` values are not the ranking composite:
without `reranker_weights` a recall ranks by `composite`. The breakdown also reports `weights_served` (always
`"default"`: a served profile
scores with the configured default weights), `profile_component` (a diagnostic: the hit's composite under the weights
the serving profile's posteriors project to, divided by its composite under the default weights; it never enters
`rank_score`), and `namespace`, `pre_entity_score`, `entity_term`, `local_factor` (1 when none applies) and
`duplicate_penalty` (the amount subtracted, 0 when none), each the 32-bit value used, so that `rank_score` equals
`pre_entity_score * entity_term * local_factor - duplicate_penalty` in 32-bit arithmetic evaluated left to right.

`include_timings=true` adds a `timings` object: `total_us`, the stage wall times
`embed_us`, `fts_us`, `ann_us`, `fresh_tail_us` and `hydrate_us` (`null` when the
stage did not run; the text and vector searches run concurrently, so the stages do
not add up), `retrieval_rounds`, and `rounds[]` with each round's
`candidate_limit`, `text_hits`, `vector_hits`, `hydrated` and `eligible` counts
and stage times. An array response becomes `{results, timings, limit_truncated}`.
An object response keeps its fields and gains `timings`. `hidden_incoming_us` measures the
post-ranking hidden incoming count, including graph access and the awaited query;
it is `null` when the step is skipped and remains numeric when the count is zero.

Every successful object response carries `limit_truncated`, including the empty
budget-capped or degraded response, the verbose multi-model response, and the
timings response. `include_result_status=true` wraps a bare list (including an
empty one) as `{results, limit_truncated}`. The flag says whether the count limit
removed an eligible ID from the bounded ranked set examined. It is computed
before the response budget trims results. A bare list carries no count-limit flag.

```
request(ops="memory.recall(query=\"ADR-016 DSL grammar\", limit=5, min_score=0.3)")
```

### `memory.feedback` — Commissive

Emit explicit feedback on a recalled entity; updates recall-domain posteriors.

| Param    | Type   | Required | Notes                                                                                                                                                                           |
| -------- | ------ | -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `id`     | uuid   | yes      | Full UUID of the recalled entity or memory. Prefixes are rejected because feedback must identify one exact record. The acknowledgement returns canonical `target_id` for reuse. |
| `signal` | string | yes      | `useful`\|`not_useful`\|`wrong`\|`explicit_positive`\|`explicit_negative`\|`implicit_positive`\|`implicit_negative`\|`correction`.                                              |

`target_id` remains an accepted input alias for `id`. Supplying both spellings in
one request is rejected before feedback is applied. The acknowledgement keeps its
canonical `target_id` response field.

```
request(ops="memory.feedback(id=\"<uuid>\", signal=\"useful\")")
```

### `memory.prune` — Commissive

Soft-delete memories below a salience threshold and/or past `expires_at`
(curation-layer, ADR-014).

| Param          | Type    | Required | Notes                                                                                                               |
| -------------- | ------- | -------- | ------------------------------------------------------------------------------------------------------------------- |
| `min_salience` | number  | no       | Soft-delete memories strictly below this value.                                                                     |
| `before`       | integer | no       | Soft-delete memories expired at/before this Unix microsecond timestamp; defaults to now; 0 skips the expiry filter. |
| `namespace`    | string  | no       | Defaults to `local`.                                                                                                |
| `dry_run`      | bool    | no       | Default false; when true, counts candidates without deleting.                                                       |

```
request(ops="memory.prune(min_salience=0.2, dry_run=true)")
```

### `memory.supersede_census` — Assertive

Inspect stored supersedes in the caller's readable namespaces. Rows targeting a
different non-local namespace are reported, including writes to declared owned
namespaces. Locally dangling edges and remote edges have separate findings.
The census checks the selected local store and reports remote targets without a
lookup.

Each page examines at most 1,000 rows or probes. The reply carries `findings`,
`examined`, `next_cursor` and `notice`. Repeat the same request with the returned
cursor while it is non-null, even after a page with empty findings. A changed
read scope or stale continuation requires a fresh census.

```
request(ops="memory.supersede_census()")
```

### `memory.vacuum` — Commissive

Run SQLite `VACUUM` to reclaim space freed by soft-deleted rows. No params.

```
request(ops="memory.vacuum()")
```

### `memory.apply_batch` — Commissive

Apply a chunk of memory rewrites under one batch name (ADR-021). Each row supersedes an existing memory with a new
one and a `supersedes` edge, creates a memory, skips a row, or lists it as a deletion candidate. Every row is checked
before anything is written; a refused row carries a reason and never stops the others. Writes go through the
`memory.remember` path in the caller's own namespace, keyed `<batch>:<old id>:<part>` (or `<batch>:create:<part>`),
so re-running a chunk writes only what is missing. An anonymous caller is refused.
Each `create` row without an `id` needs a distinct `part` within the call. An omitted `part`
defaults to 1, so multiple creates that omit it share `<batch>:create:1`; all rows with that key
are refused with `duplicate-key`, even when their content differs. Set distinct parts such as
1 and 2 to create both memories, and keep those parts on an exact retry to dedupe them.
Within a call, identical `supersede` payloads apart from `part` preserve all existing keyed replays or, if
none exist, the earliest new row, and refuse other new rows with `duplicate-payload`, the matched row's
zero-based index, and its part.

| Param     | Type   | Required | Notes                                                                                                                                                                                                                                                                                                                                              |
| --------- | ------ | -------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `batch`   | string | yes      | At most 128 characters; stored on every written row as `properties.batch`.                                                                                                                                                                                                                                                                         |
| `rows`    | array  | yes      | 1 to 200 rows `{id?, part?, action, content?, memory_type?, salience?, properties?, tags?}`; `action` is `supersede`, `create`, `skip` or `delete-candidate`. Every no-id `create` needs a distinct `part`; omitted parts default to 1, and all rows sharing a key are refused as `duplicate-key`. Salience above 0.4 needs `properties.verified`. |
| `dry_run` | bool   | no       | Default true: checks every row and reports the plan without writing. Pass false to write.                                                                                                                                                                                                                                                          |

```
request(ops="memory.apply_batch(batch=\"rewrite-1\", rows=[{\"action\": \"skip\", \"id\": \"<uuid>\"}])")
```

---

## `brain` pack — 17 verbs

Recall-tuning profiles: Beta-posterior scoring, profile lifecycle, and the actor/
namespace/consumer-kind resolution table that picks which profile serves a given
caller. Optional; load with `KHIVE_PACKS=kg,brain`.

### `brain.event_counts` — Assertive

Windowed event counts grouped by kind, actor, and verb over the event plane (ADR-103
Stage 1, #724 Ask A). `feedback_explicit` events are additionally split by
`served_by_profile_id`, signal, and `payload.originating_verb` (direct
`brain.feedback` versus `brain.auto_feedback`). Legacy feedback rows without the origin
marker fall back to their stored event verb. Events carrying a `work_class` (today:
`phase_started`/`phase_completed`/`phase_cancelled` payloads, or `payload.resource.work_class`
on a dispatch audit row) split by `counts_by_work_class`. Events carrying
`payload.resource.cost_unit` (ADR-103 Amendment 1, stamped on every successful verb dispatch
since PR #927) sum into `total_cost_unit` and `cost_unit_by_verb`; both are omitted, not
zero-filled, when no event in the window carries `cost_unit`. Events without a `cost_unit`
(pre-Amendment-1 events, or errored/denied dispatches) simply do not contribute. When
`truncated` is `true`, these sums are computed over the fetched page only, same as the other
`counts_by_*` fields.

| Param        | Type                       | Required | Notes                                                                                                                                                                                                                                                                                                                                      |
| ------------ | -------------------------- | -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `since`      | string                     | yes      | Window start, ISO-8601/RFC-3339 datetime. Inclusive.                                                                                                                                                                                                                                                                                       |
| `until`      | string                     | no       | Window end, ISO-8601/RFC-3339 datetime. Exclusive. Defaults to now.                                                                                                                                                                                                                                                                        |
| `actor`      | string                     | no       | Defaults to the authorized caller. A filter prefixed with `actor:`, `anonymous:`, or `agent:` matches a stored label exactly. Self access compares kind and id; foreign access checks the raw id for `actor:` and the full label for other reserved kinds against the caller's visible set. Other filters match bare and canonical labels. |
| `all_actors` | bool                       | no       | Default false. True requests all actors and requires the caller's exact actor id in the serving runtime's `[brain] fleet_readers`. Cannot be combined with an explicit `actor`.                                                                                                                                                            |
| `kind`       | string                     | no       | Filter to a single EventKind (e.g. `"recall_executed"`). Omit for all.                                                                                                                                                                                                                                                                     |
| `verb`       | string or array of strings | no       | Filter to one verb name (e.g. `"search"`) or a non-empty array of names, matched exactly against each row's stored verb. A name no row carries counts zero rather than being refused. Omit for all verbs.                                                                                                                                  |
| `group_by`   | array                      | no       | Only `["verb", "actor"]`, in that order. Omission or null adds no cross; duplicates, reversed/other pairs and unknown dimensions are rejected.                                                                                                                                                                                             |
| `exhaustive` | bool                       | no       | Default false. Use the existing full-window cursor walk; windows above 2,000,000 events are refused. The live view is best-effort, not a transactional snapshot.                                                                                                                                                                           |

```
request(ops="brain.event_counts(since=\"2026-07-01T00:00:00Z\")")
```

For an actor of kind `actor`, the canonical stored label is `actor:` followed by
the unmodified raw principal id, prepending the prefix exactly once. The default
scope also matches a historical bare alias only when the raw id does not begin
with any prefix reserved by `RUNTIME_STAMPED_ACTOR_KINDS`: `actor:`, `anonymous:`,
or `agent:`. Such prefixed ids match only their canonical stored label. The default
`counts_by_actor` combines the permitted spellings under one caller-label key, or
has no keys when no events match. Other actor kinds match their exact caller label.
Explicit `actor` and `all_actors=true` reads preserve stored actor keys. The caller
label is the actor id for kind `actor`, otherwise `kind:id`; an anonymous caller
therefore defaults to `anonymous:local`. A visible foreign actor is readable only
when explicitly requested. An allowlisted aggregate reader also defaults to its
own events unless it supplies `all_actors=true`. Client-local configuration cannot
grant aggregate access on a serving daemon.

For example, principal id `actor:caller-a` writes `actor:actor:caller-a` and uses
`actor="actor:actor:caller-a"` for an explicit self read. The filter
`actor="actor:caller-a"` instead selects the canonical label for principal
`caller-a`, requiring visibility of that identity even when the filter equals
the caller's raw id. Likewise, a named principal with id `anonymous:local` uses
`actor="actor:anonymous:local"` for an explicit self read; the exact filter
`actor="anonymous:local"` selects the anonymous principal and requires visibility
of that full label. Prefix parsing happens once, and self access compares the
token's kind and id rather than its collapsed caller label.

The reserved-kind list is shared with the gate's `ActorRef` definition, not a
closed kind enum. Custom kinds outside that list are not covered by the
historical-alias separation guarantee. A new runtime-stamped kind must be added
to the shared list and covered by per-kind event-count tests. See
[configuration](../configuration.md#brain-read-scope) and
[ADR-103 Amendment 5](../adr/ADR-103-resource-attribution-model.md#amendment-5-2026-09-10-caller-scoped-brain-reads).

Optional `group_by=["verb","actor"]` returns
`counts_by_verb_and_actor: {<verb>: {<actor>: <count>}}`. The map contains only
observed cells, with no delimiter joining the keys. A requested empty cross is
`{}`. Omission or null leaves both cross keys absent. Actor keys use precisely
the existing `counts_by_actor` rules: default caller aliases coalesce, while an
explicit actor or `all_actors=true` preserves stored labels.

The cross uses the same filtered events as the marginals. When `truncated=true`,
only `counts_by_verb_and_actor_page_scoped` is emitted; the complete-looking
cross key is absent. Existing marginal field names are unchanged. Limits count
event rows, not distinct group cells, so a denser cross cannot trigger a separate
cap. An occupied-cell count cannot exceed the number of events aggregated.

`counts_by_label: {<label>: <count>}` counts `RecallExecuted` events by the `label`
the recall was called with. Events of other kinds and recalls without a label are
not counted there, and the key is absent when no matching event carries a label.
When `truncated=true` it is emitted as `counts_by_label_page_scoped` instead.

For a dispatch-audit census, request `kind="audit"` with the cross. That filter
is applied before the existing event cap; the special unfiltered audit/non-audit
budget split is unnecessary on this single-kind path. Use `exhaustive=true`
when a sampled answer is insufficient, retaining the existing safety bound and
best-effort live-window caveat. `window_event_total` remains independently read.

```text
request(ops='brain.event_counts(since="2026-09-01T00:00:00Z", until="2026-09-02T00:00:00Z", kind="audit", group_by=["verb","actor"], exhaustive=true)')
```

Optional `verb` is applied in the query beside `kind` and `actor`, before the
window cap, so `window_event_total`, every `counts_by_*` map and
`counts_by_error_class` describe the named verbs alone. The result echoes `verb`
as it echoes `kind`. An array holds at most 64 names, repeats included, and a
repeated name matches once; a longer array is refused with `invalid_params`.
The failure classes of one verb then take one call:

```text
request(ops='brain.event_counts(since="2026-09-01T00:00:00Z", until="2026-09-02T00:00:00Z", kind="audit", verb="search", exhaustive=true)')
```

### `brain.event_page` — Assertive

Page stored event rows and their payloads in ascending timestamp/ID order, inside the
caller's visible namespaces; the verb writes nothing. The cursor is a position in a live
window, not a snapshot: a later page can only contain rows with greater stored keys. GTD
audit rows, current and historical, carry no task ID or prior/new status, and the page
infers none. A response is capped at 4 MiB; a page over the cap is refused, and a single
row over it is refused with that row's `event_id` and a `resume_after` cursor that skips it.

| Param                | Type    | Required | Notes                                                                                                    |
| -------------------- | ------- | -------- | -------------------------------------------------------------------------------------------------------- |
| `since`              | string  | yes      | Inclusive window start, RFC 3339, or a date in the display timezone.                                     |
| `until`              | string  | no       | Exclusive window end. Omitted on the first page, it freezes at now; continuations keep that bound.       |
| `kind`               | string  | no       | One EventKind, combined with `kinds` and deduplicated.                                                   |
| `kinds`              | array   | no       | EventKind names; omit for all kinds.                                                                     |
| `namespaces`         | array   | no       | At most 16, intersected with current visibility. Default is the request namespace; `[]` selects nothing. |
| `exclude_namespaces` | array   | no       | At most 32 namespaces excluded before paging.                                                            |
| `actor`              | string  | no       | Same aliases and visibility policy as `brain.event_counts`; defaults to the caller.                      |
| `all_actors`         | bool    | no       | Requires the serving `[brain] fleet_readers` allowlist; cannot be combined with `actor`.                 |
| `limit`              | integer | no       | Page size 1 to 1000; default 100.                                                                        |
| `after`              | string  | no       | Opaque `next_after` from the previous page; filters, principal and visibility must still match.          |

The result carries `count`, `events`, `has_more`, `next_after`, the resolved `since` and
`until`, `scope.namespaces`, and `consistency: "live_ordered_window"`.

```
request(ops="brain.event_page(since=\"2026-10-01T00:00:00Z\", kind=\"audit\", limit=50)")
```

### `brain.profiles` — Assertive

List profiles, optionally filtered by lifecycle.

| Param       | Type   | Required | Notes                                           |
| ----------- | ------ | -------- | ----------------------------------------------- |
| `lifecycle` | string | no       | `active`\|`inactive`\|`archived`; omit for all. |

```
request(ops="brain.profiles(lifecycle=\"active\")")
```

### `brain.profile` — Assertive

Profile metadata, latest snapshot, current state summary.

| Param        | Type   | Required | Notes                                                         |
| ------------ | ------ | -------- | ------------------------------------------------------------- |
| `profile_id` | string | yes      | Profile ID string (e.g. `"balanced-recall-v1"`) — not a UUID. |

The response also carries `posterior_means`, an object `{relevance, salience, temporal}` holding the mean of each stored
posterior (`null` when the profile has no state snapshot), and `local_factor`, the shared-pool factor set when the profile
was created (`null` means no factor, the same as 1). A served profile scores with the configured default weights, so
`posterior_means` is a diagnostic of what the posteriors project to, not what recall serves.

`resolving_bindings` lists wildcard or actor-visible binding selectors that select this profile
for a concrete `recall`, `knowledge_compose` or `rerank` consumer in the response's `namespace`
catalog. A wildcard actor is checked with the anonymous consumer context, so the list can include
a binding that serves other callers even when the current named caller has a more specific binding.
Foreign-namespace selectors are excluded, as are selectors for which every matching concrete
consumer selects a different profile.
`serving_through_visible_binding_while_inactive` is true exactly when lifecycle is `inactive`
and this list is nonempty; false makes no claim about hidden bindings. Active versus inactive
lifecycle governs only the unbound fallback; a bound, non-archived profile serves regardless.

```
request(ops="brain.profile(profile_id=\"implementer-recall-v1\")")
```

### `brain.resolve` — Assertive

Show which profile would serve a caller context.

| Param           | Type   | Required | Notes                                                                                                       |
| --------------- | ------ | -------- | ----------------------------------------------------------------------------------------------------------- |
| `consumer_kind` | string | yes      | Verb/operation type about to be performed (e.g. `"recall"`).                                                |
| `actor`         | string | no       | Defaults to the authorized caller. An explicit foreign actor must be in the caller's visible namespace set. |
| `namespace`     | string | no       | Default `*` (wildcard match).                                                                               |

```
request(ops="brain.resolve(consumer_kind=\"recall\")")
```

Resolution retains wildcard binding fallback. For anonymous callers, an omitted
actor remains wildcard-only and does not match explicit `local` or
`anonymous:local` bindings. An explicit caller label is permitted; other actor ids
require visibility. There is no `all_actors` resolution mode.

### `brain.activate` — Commissive

Move a profile to Active for the unbound fallback. A bound, non-archived profile serves regardless
of active versus inactive lifecycle. Serving reads profile state per request and no background
update loop is started. Inspect `brain.profile`'s `resolving_bindings` and
`serving_through_visible_binding_while_inactive` for visible binding status.

| Param        | Type   | Required | Notes                |
| ------------ | ------ | -------- | -------------------- |
| `profile_id` | string | yes      | Profile to activate. |

```
request(ops="brain.activate(profile_id=\"implementer-recall-v1\")")
```

### `brain.deactivate` — Commissive

Move a profile to Inactive while retaining state. Active versus inactive lifecycle governs only
the unbound fallback; deactivation does not remove bindings or stop a bound, non-archived profile
from serving. `brain.profile` reports `resolving_bindings` and
`serving_through_visible_binding_while_inactive` for visible binding status.

| Param        | Type   | Required | Notes                  |
| ------------ | ------ | -------- | ---------------------- |
| `profile_id` | string | yes      | Profile to deactivate. |

```
request(ops="brain.deactivate(profile_id=\"implementer-recall-v1\")")
```

### `brain.archive` — Declaration

Move a profile to Archived (read-only, audit-retained).

| Param        | Type   | Required | Notes               |
| ------------ | ------ | -------- | ------------------- |
| `profile_id` | string | yes      | Profile to archive. |

```
request(ops="brain.archive(profile_id=\"deprecated-recall-v0\")")
```

### `brain.reset` — Declaration

Reset posteriors to priors (preserves event history).

| Param        | Type   | Required | Notes                                                         |
| ------------ | ------ | -------- | ------------------------------------------------------------- |
| `profile_id` | string | no       | Must exist and be active. Defaults to `"balanced-recall-v1"`. |

```
request(ops="brain.reset(profile_id=\"implementer-recall-v1\")")
```

### `brain.feedback` — Commissive

Emit a `FeedbackExplicit` event into the shared log.

Use `id` for the target record. The legacy `target_id` spelling remains
accepted; supplying both is rejected. Successful responses retain the
`target_id` field.

| Param                  | Type   | Required | Notes                                                                                                                                              |
| ---------------------- | ------ | -------- | -------------------------------------------------------------------------------------------------------------------------------------------------- |
| `id`                   | uuid   | yes      | Memory note or entity the feedback applies to.                                                                                                     |
| `signal`               | string | yes      | Same signal set as `memory.feedback`.                                                                                                              |
| `served_by_profile_id` | string | no       | Profile that served the rated result.                                                                                                              |
| `serve_attribution`    | string | no       | `profile`\|`unattributed`\|`unspecified`; unattributed implicit feedback is forced to zero weight, while explicit/correction feedback is rejected. |
| `section_signals`      | object | no       | Per-section signals for `knowledge_compose` profiles: `{"section_name": "useful"\|"not_useful"\|"wrong"}`.                                         |
| `scorer_run_id`        | string | no       | ADR-081 scorer-pass id; must pair with `serve_ledger_id`.                                                                                          |
| `serve_ledger_id`      | string | no       | ADR-081 `brain_serve_ledger` row id; must pair with `scorer_run_id`.                                                                               |

```
request(ops="brain.feedback(id=\"<uuid>\", signal=\"useful\")")
```

`brain.emit` is a deprecated internal subhandler for trusted Rust registry callers.
Use canonical `id`; legacy `target_id` remains accepted, and supplying both is
rejected. Successful responses retain `verb: "brain.feedback"` and `target_id`;
persisted events retain the `brain.feedback` verb and
`originating_verb: "brain.emit"`.

### `brain.auto_feedback` — Commissive

Record caller-attributed feedback for one recall result, or submit up to 100 items in one atomic batch.

| Param                  | Type   | Required    | Notes                                                                                                                                                                            |
| ---------------------- | ------ | ----------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `query`                | string | per result  | The recall query that produced the results.                                                                                                                                      |
| `results`              | array  | per result  | Recall result objects retained as candidate context: objects with an `id` field (result UUID or compact id) and optionally `served_by_profile_id`; bare id strings are rejected. |
| `target_id`            | string | with signal | Full UUID or compact id; must match the `id` or `full_id` of exactly one result.                                                                                                 |
| `signal`               | string | no          | `unjudged` records `feedback_unjudged` telemetry without training; `useful`, `not_useful`, `wrong` record judgments. Omission abstains: no feedback event or posterior update.   |
| `served_by_profile_id` | string | no          | Profile that served the recall.                                                                                                                                                  |
| `serve_attribution`    | string | no          | Serve-time tri-state; otherwise copied from the selected result.                                                                                                                 |
| `scorer_run_id`        | string | no          | Supply with `serve_ledger_id`; `unjudged` keeps the pair unclaimed, judgments claim it atomically.                                                                               |
| `serve_ledger_id`      | string | no          | Supply with `scorer_run_id`; must match the serve.                                                                                                                               |
| `namespace`            | string | no          | Exact event and posterior namespace. In a batch it applies to every item and must match the request namespace.                                                                   |
| `items`                | array  | batch       | Array of 0 to 100 objects, each using the single-result fields above.                                                                                                            |

A batch accepts only `items` and optional `namespace` at the top level. Put `query`,
`results` and other single-result fields inside each item. If an item specifies a
namespace, it must repeat the explicit batch namespace as a string. Both an
explicit null namespace and `items=null` are invalid. A policy that admits
batches must authorize the outer `items` request and each single-result request
it contains. The outer check also applies to an empty batch. A policy that
only admits single-result requests continues to admit those requests individually.
The response carries one receipt per item in input order under `results`. An empty
array returns `{"results":[]}`. Member refusals identify their position.
A storage failure associated with a member carries a zero-based `member_index`
when detected before writing or after a confirmed rollback. Batch-wide and
uncertain transaction failures retain their storage outcome.

Within each single-result object, the serve-attribution fields are one pair and take precedence over the selected
result's pair. If neither field is supplied, both fields are copied from the
selected result together. Feedback events retain the canonical event verb
`brain.feedback` and record the originating feedback handler in
`payload.originating_verb`.

```
request(ops="memory.recall(query=\"x\", limit=5) | brain.auto_feedback(query=\"x\", results=[{\"id\": $prev[0].id}], target_id=$prev[0].id, signal=\"implicit_positive\")")
```

### `brain.mark_turn` — Commissive

Emit a `PhaseStarted` event with `work_class="actor_turn"` carrying the calling actor and
a timestamp. Callers invoke it once per bounded unit of work (a wake, a turn) so
`brain.event_counts`'s `counts_by_work_class["actor_turn"]`, grouped by actor, gives a
per-actor denominator (e.g. `feedback_explicit / actor_turn`) that is not biased toward
whichever actor issues the most raw verb calls. Reuses the existing ADR-103 Stage 1
`PhaseStarted`/`work_class` vocabulary rather than a new event kind. Best-effort — never
fails the caller's turn.

| Param   | Type   | Required | Notes                                                                                                                                             |
| ------- | ------ | -------- | ------------------------------------------------------------------------------------------------------------------------------------------------- |
| `label` | string | no       | Free-form label for this unit of work (e.g. `"wake"`, `"turn"`), recorded in the event payload's `phase` field. Does not affect the `work_class`. |

```
request(ops="brain.mark_turn(label=\"wake\")")
```

### `brain.bind` — Declaration

Write a row in the profile resolution table.

| Param           | Type    | Required | Notes                                                                                                                    |
| --------------- | ------- | -------- | ------------------------------------------------------------------------------------------------------------------------ |
| `profile_id`    | string  | yes      | Must exist.                                                                                                              |
| `actor`         | string  | no       | Default `*` (all actors).                                                                                                |
| `namespace`     | string  | no       | Default `*` (all namespaces).                                                                                            |
| `consumer_kind` | string  | no       | Default `*`; specific values must be declared by a loaded consumer pack. Unknown values are rejected with the valid set. |
| `priority`      | integer | no       | Higher wins on multiple matches (default 0).                                                                             |

```
request(ops="brain.bind(profile_id=\"implementer-recall-v1\", actor=\"role:implementer\")")
```

### `brain.unbind` — Declaration

Remove rows from the profile resolution table. At least one filter is required.

| Param           | Type   | Required | Notes                            |
| --------------- | ------ | -------- | -------------------------------- |
| `profile_id`    | string | no       | AND-combined with other filters. |
| `actor`         | string | no       |                                  |
| `namespace`     | string | no       |                                  |
| `consumer_kind` | string | no       |                                  |

```
request(ops="brain.unbind(actor=\"role:implementer\")")
```

The result includes `removed`, the number of matching bindings deleted. A successful
request that matched nothing returns `removed: 0`. The legacy `unbound` field carries
the same count for compatibility.

### `brain.bindings` — Assertive

List the authorized caller's rows in the profile resolution table, optionally
narrowed by profile, namespace, and consumer kind. The actor filter matches exact
binding rows; wildcard fallback belongs to profile resolution, not this listing.

| Param           | Type   | Required | Notes                                                                                                                                              |
| --------------- | ------ | -------- | -------------------------------------------------------------------------------------------------------------------------------------------------- |
| `profile_id`    | string | no       |                                                                                                                                                    |
| `actor`         | string | no       | Defaults to the caller label (`anonymous:local` for an anonymous caller). An explicit foreign actor must be in the caller's visible namespace set. |
| `namespace`     | string | no       |                                                                                                                                                    |
| `consumer_kind` | string | no       |                                                                                                                                                    |

```
request(ops="brain.bindings(consumer_kind=\"recall\")")
```

The caller's own label is always permitted as an explicit actor filter. There is
no `all_actors` binding-list mode.

### `brain.create_profile` — Declaration

Create a new brain profile with a given name and optional seed priors.

| Param           | Type   | Required | Notes                                                                                                                                                                    |
| --------------- | ------ | -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `name`          | string | yes      | Profile ID (alphanumeric + hyphens), must be unique.                                                                                                                     |
| `description`   | string | no       | Human-readable description.                                                                                                                                              |
| `consumer_kind` | string | no       | Default `"recall"`.                                                                                                                                                      |
| `seed_priors`   | object | no       | Section priors only: `{"section_posteriors": {"overview": {"alpha": 2.0, "beta": 2.0}}}`. Recall priors cannot be seeded at creation; other top-level keys are rejected. |
| `local_factor`  | number | no       | Finite number in [0.5, 1]; see below. Anything else is refused and no profile is created.                                                                                |

```
request(ops="brain.create_profile(name=\"implementer-recall-v2\", consumer_kind=\"recall\")")
```

`local_factor` is stored with the profile record and is set only here: no verb edits it, `brain.reset` keeps it, and a
different value is a new profile. When the profile serves a `memory.recall`, the `rank_score` of every candidate in the
`local` namespace (the shared pool) is multiplied by it and every other candidate by 1. A profile created without it
behaves as factor 1.

### `brain.register_adapter` — Declaration

Register an adapter integrity record so the router only composes adapters matching the
active base model revision.

| Param                 | Type   | Required | Notes                                                       |
| --------------------- | ------ | -------- | ----------------------------------------------------------- |
| `adapter_id`          | string | yes      | Stable adapter identifier (used as the entity name).        |
| `content_hash`        | string | yes      | Content hash of the adapter weights.                        |
| `base_model_revision` | string | yes      | Must match the active revision or registration is rejected. |
| `metadata`            | object | no       | Merged into entity properties.                              |

```
request(ops="brain.register_adapter(adapter_id=\"lora-v3\", content_hash=\"<sha256>\", base_model_revision=\"2026-07-01\")")
```

---

## `comm` pack — 20 verbs

Actor-to-actor messaging with threading. Optional; load with `KHIVE_PACKS=kg,comm`.

### `comm.send` — Commissive

Send a message, optionally threaded.

The atomic outbound/inbound write preserves the full body on both notes. If either copy's
embedding input is bounded, the successful response includes the standard `warnings` advisory.

| Param       | Type   | Required | Notes                                                                                                                                                                                           |
| ----------- | ------ | -------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `to`        | string | yes      | Actor label, e.g. `"lambda:leo"`. Both copies land in the caller's namespace; no cross-namespace write occurs.                                                                                  |
| `content`   | string | yes      | Non-empty message body.                                                                                                                                                                         |
| `subject`   | string | no       | Optional subject line.                                                                                                                                                                          |
| `thread_id` | uuid   | no       | Optional full thread UUID. Prefixes are rejected because a thread root is an explicit stable reference. Accepted complete spellings normalize to canonical lowercase dashed form.               |
| `self_send` | bool   | no       | Default false. Required when `to` matches the configured sender actor; otherwise the send is rejected. The anonymous `local` fallback is exempt. Use true only for an intentional note to self. |

```
request(ops="comm.send(to=\"lambda:leo\", subject=\"PR ready\", content=\"#600 is open for review\")")
```

Returns `{id, full_id, thread_id, ...}`. `full_id` and `thread_id` remain canonical
36-character UUIDs in Agent mode; pass the returned `thread_id` unchanged to a later send.

### `comm.delivered` — Assertive

Confirm the internal inbound sibling for a `comm.send` or `comm.reply`
outbound UUID. This is a read-only exact correlation lookup; it does not infer
delivery from content and does not report later SMTP or other external
transport status. The matching inbound note must belong to the caller's
namespace and carry the caller as `from_actor`.

| Param | Type | Required | Notes                                                                                                                                                              |
| ----- | ---- | -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `id`  | uuid | yes      | Full `full_id` from a successful send/reply, or `outbound_id` surfaced by an ambiguous atomic-write error. Prefixes are rejected; the UUID is the correlation key. |

Returns `{id, status, delivered, inbound_count}`. A successful lookup is
conclusive: `status` is `delivered` when `inbound_count > 0`, otherwise
`undelivered`. A lookup error leaves the delivery outcome uncertain.
Ordinary atomic-write failures leave neither copy and do not require this
lookup. Loss of the entire MCP response also loses the generated UUID and is
outside this operation's contract.

```
request(ops="comm.delivered(id=\"<full-outbound-uuid>\")")
```

### `comm.transport_status` — Assertive

Read sender-local transport status from the runtime's own records and verified
recipient receipts. The operation reads only the caller's primary namespace.

| Param | Type | Required | Notes                                                                            |
| ----- | ---- | -------- | -------------------------------------------------------------------------------- |
| `id`  | uuid | yes      | Full outbound UUID from `comm.send` or `comm.reply`; short prefixes are refused. |

Returns exactly `{id, status}`. `id` remains a canonical full UUID in Agent mode.
`status` is `pending`, `recipient_stored`, `recipient_quarantined`, `failed`,
or `unknown`. A service admission or hold remains `pending`; a verified receipt
can supersede a local permanent failure. No record in the primary namespace
returns `unknown`, including when another namespace contains that UUID.

Across re-encrypted envelopes, a receipt row wins; otherwise the highest local
envelope sequence wins. The read preserves envelope bytes and retry timestamps.
`comm.delivered` keeps its separate internal dual-write confirmation contract.

```
request(ops="comm.transport_status(id=\"<full-outbound-uuid>\")")
```

### `comm.inbox` — Assertive

List and page through the caller's filtered inbound messages (default) or sent
history (`box="sent"`).
The response keeps the inbox envelope and adds explicit bounded-count metadata.
`unread_count` is the mailbox-wide unread count for the caller — independent of
the page window and of `status` and sender filters — and is exact below
`unread_count_cap` (1,000). When `unread_count_saturated` is `true`, the count
equals the cap and means "at least this many"; `false` means it is exact. Sent
rows report zero and `false`.
With `wait_ms`, an initially empty fully filtered page waits for a newly
committed matching message and otherwise returns at the deadline.

| Param                | Type    | Required | Notes                                                                     |
| -------------------- | ------- | -------- | ------------------------------------------------------------------------- |
| `limit`              | integer | no       | Default 20, max 200.                                                      |
| `box`                | string  | no       | `inbox` (default)\|`sent`. Sent rows are scoped to the caller.            |
| `offset`             | integer | no       | Default 0; offset after every supplied filter.                            |
| `status`             | string  | no       | Inbox-only: `unread` (default)\|`read`\|`all`.                            |
| `wait_ms`            | integer | no       | Long-poll only when the initial page is empty; default 0, max 30,000.     |
| `from_actor`         | string  | no       | Exact sender; mutually exclusive with `from_prefix`.                      |
| `from_prefix`        | string  | no       | Sender prefix; mutually exclusive with `from_actor`.                      |
| `exclude_from_actor` | string  | no       | Exclude an exact sender actor label.                                      |
| `to_actor`           | string  | no       | Sent-only exact recipient actor filter.                                   |
| `since`              | string  | no       | Inclusive RFC 3339 lower bound on top-level `created_at`.                 |
| `before`             | string  | no       | Exclusive RFC 3339 upper bound on top-level `created_at`.                 |
| `subject_contains`   | string  | no       | Case-insensitive non-empty subject substring; null subjects do not match. |
| `content_contains`   | string  | no       | Case-insensitive non-empty content substring.                             |
| `fields`             | array   | no       | Non-empty message-field projection shared with `comm.thread`.             |

```
request(ops="comm.inbox(limit=10)")
request(ops="comm.inbox(status=\"all\", content_contains=\"timeout\", offset=200)")
request(ops="comm.inbox(box=\"sent\", to_actor=\"lambda:leo\", since=\"2026-08-01T00:00:00Z\", fields=[\"id\",\"subject\",\"sent_at\"])")
request(ops="comm.inbox(limit=10, wait_ms=30000)")
```

The long-poll wake is process-local and carries no payload. Every wake re-runs
the same scoped query, and the response shape is identical to an immediate inbox call.

Every returned message uses the hyphenated full UUID for `id`, so the value is
always accepted unchanged by `comm.read`, `comm.reply`, or `comm.thread`, even
when two messages share an eight-character prefix. `full_id` remains an alias
for compatibility, while `short_id` is the compact display-only prefix.
Responses also carry `offset`, `has_more`, and `next_offset`; repeat the same
filtered call with each non-null `next_offset` to enumerate every match without
marking it read. All filters are ANDed. Time bounds use response `created_at`,
not optional transport `sent_at` metadata.

`fields` accepts the ordinary top-level message keys plus stable property
aliases (`comm_schema_version`, `from_actor`, `to_actor`, `thread_id`,
`sent_at`, `outbound_ref`, `sent_by_process`, `idempotency_key`, `origin`,
`trust`, `labels`, `tags`). `tags` is the array the sender passed to
`comm.send` or `comm.reply`, `null` on a message sent without tags; `labels` is
the screening label list of an ingested external message. Unknown names and an
empty list are errors. Omit it for the existing full-body response.

### `comm.unread` — Assertive

Count-only view of the caller's unread inbound messages — the same filter as
`comm.inbox(status="unread")`, without message payloads. Takes no parameters.
Returns `{count, count_cap, count_saturated, actor}` with the same 1,000-row
bound as the inbox metadata: `count_saturated=false` is exact, while `true`
means `count == count_cap` is a lower bound.

```
request(ops="comm.unread()")
```

### `comm.read` — Declaration

Fetch and mark one or more inbound messages. Successful results return `subject`, `content`,
`from`, `to`, `direction`, and `created_at` alongside the existing acknowledgement fields.
Pass `body=false` for the prior acknowledgement-only shape. Failed or indeterminate marks do
not add message fields. Outbound messages cannot be marked read. Mark writes
are best-effort: validation errors (not found, wrong kind, outbound direction, wrong addressee)
remain fatal, but a post-read mark failure returns `status: "failed"`, `read: false`, and
`mark_error`. A write whose execution seam terminated after being accepted (so it may already
have applied) instead returns `status: "unknown"`, `read: null`, and `mark_error` — check the
message's current state through `comm.inbox` before re-issuing; re-issuing is safe, since marking
a message read is idempotent. Successful items carry `status: "success"`; inspect each result and
re-issue failures (or unresolved unknowns) later.

| Param  | Type            | Required    | Notes                                                                   |
| ------ | --------------- | ----------- | ----------------------------------------------------------------------- |
| `id`   | string          | conditional | One 8-char prefix or full UUID; mutually exclusive with `ids`.          |
| `ids`  | array of string | conditional | 1-500 IDs; mutually exclusive with `id`. All targets validate up front. |
| `body` | bool            | no          | Defaults to true; false omits top-level message fields.                 |

```
request(ops="comm.read(id=\"<message-id>\")")
request(ops="comm.read(ids=[\"<message-id-1>\", \"<message-id-2>\"])")
request(ops="comm.read(id=\"<message-id>\", body=false)")
```

Exactly one of `id` or `ids` is required. The bulk response contains ordered
`results` plus `requested_count`, `unique_count`, `marked_count`, `unknown_count`, and
`failed_count`, with aggregate `status=success|partial|failed|unknown`. Bulk updates are not atomic
across messages: validation errors
reject the call before any write, while later storage errors appear in each
item's `read` and optional `mark_error`.

### `comm.mark_read` — Declaration

Canonical named bulk mark-read. It accepts the same inbound targets and returns the same bulk
summary and acknowledgement fields as `comm.read(ids=[...])`, while adding an all-or-nothing
mutation mode. It does not add message fields.

| Param    | Type            | Required | Notes                                                                                            |
| -------- | --------------- | -------- | ------------------------------------------------------------------------------------------------ |
| `ids`    | array of string | yes      | 1-500 prefixes or full UUIDs. All targets validate up front; duplicate resolved IDs update once. |
| `atomic` | bool            | no       | Default false. True commits every unique mark in one transaction or rolls the full set back.     |

```
request(ops="comm.mark_read(ids=[\"<message-id-1>\", \"<message-id-2>\"])")
request(ops="comm.mark_read(ids=[\"<message-id-1>\", \"<message-id-2>\"], atomic=true)")
```

With the default `atomic=false`, complete prevalidation is followed by the existing best-effort
per-target storage updates; inspect `read` and `mark_error`. With `atomic=true`, every target is
rechecked for namespace, message kind, inbound direction, and addressee inside one transaction.
A failed recheck or transaction statement returns an operation error and leaves every target
unchanged. A `side_effects_unknown` storage error means the transaction stayed indivisible but its
commit outcome could not be confirmed; callers must not blindly retry that case. The affected writer
is retired instead of being reused.
Retrieve content separately through `comm.inbox` or `comm.thread`.

### `comm.reply` — Commissive

Reply to a message, threading linkage.

Replies use the same full-source storage and embedding-truncation `warnings` contract as
`comm.send`.

| Param     | Type   | Required | Notes                                                       |
| --------- | ------ | -------- | ----------------------------------------------------------- |
| `id`      | string | yes      | 8-char prefix or full UUID of the message being replied to. |
| `content` | string | yes      | Non-empty reply body.                                       |

```
request(ops="comm.reply(id=\"<message-id>\", content=\"On it.\")")
```

### `comm.thread` — Assertive

Retrieve all messages in a conversation thread, ordered chronologically.

| Param          | Type    | Required | Notes                                                                                                     |
| -------------- | ------- | -------- | --------------------------------------------------------------------------------------------------------- |
| `id`           | string  | yes      | Thread root: 8-char prefix or full UUID of the originating message, or a forum topic's full UUID or slug. |
| `limit`        | integer | no       | Default 100, max 500.                                                                                     |
| `order`        | string  | no       | `asc` (default)\|`desc`.                                                                                  |
| `after`        | string  | no       | Message-id or RFC 3339 cursor in the chosen order.                                                        |
| `after_number` | integer | no       | Forum topics only: posts numbered above this value, 0 or more.                                            |
| `fields`       | array   | no       | Same strict message-field projection as `comm.inbox`.                                                     |

```
request(ops="comm.thread(id=\"<thread-root-id>\")")
request(ops="comm.thread(id=\"<thread-root-id>\", fields=[\"id\",\"from_actor\",\"sent_at\"])")
```

A forum topic's full UUID or slug reads the topic, for a current participant only: every post's
outbound copy in number order, with `read` taken from the caller's own copy, and a `topic` object
holding `id`, `slug`, `title`, `participants` and `last_number`. Any other caller receives the
`not_found` an unknown id receives. A topic refuses `after`, `order="desc"` and `mailbox_actor`,
and is paged with `after_number`; a conversation thread refuses `after_number`.

### `comm.probe` — Assertive

Strictly read-only poll for new inbound message metadata and a stale-unread count. No
read-flag mutation, no writes: designed for monitors polling every ~30 seconds, served by
a single cheap indexed query. Returns a `cursor_us` high-water mark, a `stale_unread_count`
of inbound messages unread past the staleness window, and a `new_messages` array of up to
100 inbound rows `{id, created_at_us, from_actor, subject?}` newer than `since_us`.

`cursor_us`/`since_us` is an opaque, monotonically increasing token, not a Unix microsecond
timestamp: round-trip whatever the previous `comm.probe` response returned as the next
call's `since_us`, and omit it for a baseline-first probe.

| Param           | Type    | Required | Notes                                               |
| --------------- | ------- | -------- | --------------------------------------------------- |
| `actor`         | string  | yes      | Actor label whose inbound mail is probed.           |
| `since_us`      | integer | no       | Opaque cursor from a prior response's `cursor_us`.  |
| `stale_minutes` | integer | no       | Staleness window for the unread count (default 20). |

```
request(ops="comm.probe(actor=\"lambda:leo\")")
request(ops="comm.probe(actor=\"lambda:leo\", since_us=42)")
```

### `comm.health` — Assertive

Read-only per-channel health snapshot. Returns the daemon-persisted heartbeat row for
every known channel, including `poll_interval_secs`, nullable advisory `stalled`, and
the live `quarantined_count`. Top-level `quarantined_count` covers the namespace-wide
parked backlog; `unattributed_quarantined_count` reports legacy rows that lack a complete
channel identity. Quarantine-only channel entries have nullable heartbeat fields and do
not fabricate daemon ownership. The channel union is capped at 200: heartbeat rows take
precedence, then quarantine-only identities fill remaining capacity in lexical channel
identity order. Top-level quarantine totals remain namespace-wide when entries are omitted.
For current rows with no known failure, `stalled` becomes true after three missed nominal
intervals; it is null for legacy/malformed rows or active failure/backoff state. This is
not a computed healthy or authoritative supervisor verdict. Health judgment belongs to
the caller. Rows are read from the caller's injected namespace (`namespace=`, defaulting
to `local` like every other comm verb). The shipped poll loop explicitly writes its
heartbeats to `local`; authorized per-tenant writers can write their own namespace. The
response echoes the namespace actually read in a `namespace` field, so an empty
`channels` array is scoped unambiguously. See the
[communication guide](communication.md) for the full response contract.

To recover, page `comm.inbox(status="all")`, inspect full rows for
`properties.quarantined`, and fetch a selected row with `get(id=...)`.
`delete(id=...)` removes it from the parked count; `delete(id=..., hard=true)`
permanently purges it. There is deliberately no automatic "release as trusted" path.
Generic message `create`/`update` mutations cannot set `channel_kind`, `channel_slug`, or
`quarantined`; those transport-owned fields are established only by `comm.ingest`.

The process-level `resource.quiet_until` is always present: the active quiet
window's RFC3339 UTC deadline, or null after monotonic expiry. It is shared
across namespaces in the executing process.

No parameters.

```
request(ops="comm.health()")
```

### `comm.quiet` — Directive

Request a process-wide cooperative quiet window for background warm and
maintenance work. Ordinary caller write policy applies.

| Param      | Type    | Required | Notes                                                                                 |
| ---------- | ------- | -------- | ------------------------------------------------------------------------------------- |
| `ttl_secs` | integer | yes      | 1 through 300, inclusive. Invalid or unknown parameters refuse before changing state. |

```
request(ops="comm.quiet(ttl_secs=30)")
```

Canonical dispatch applies its normal integer normalization: a whole-valued
JSON number such as `1.0` is accepted; `1.5` is refused.

Returns `{quiet_until: "<RFC3339 UTC deadline>"}`. Renewals keep the later
monotonic deadline; shorter requests cannot revoke an active window.
`comm.health.resource.quiet_until` is always present and becomes null on expiry.
The deadline spans namespaces in the executing process, is not durable and does
not coordinate other daemons. It is checked at background supervisor entry,
before KG/Knowledge background embedding and before Knowledge snapshot warming.
Foreground work, in-flight work, finalization, shutdown and channel delivery
continue. Normal audit failure after handler execution does not roll back the
deadline. See the [full quiet contract](../../crates/khive-pack-comm/docs/api/channel-health.md#commquiet--bounded-background-deferral).

### `comm.suppression_add` — Commissive

Add an email suppression entry. Address values are normalized with the shared email
recipient normalizer; domain values are ASCII-lowercased and match that exact domain only.
An entry is unique per `(scope, kind, value, source)`; a duplicate refuses with a conflict.
Only the configured caller actor or an actor allowed as an external sender may add entries.

| Param    | Type   | Required | Notes                                                                   |
| -------- | ------ | -------- | ----------------------------------------------------------------------- |
| `scope`  | string | yes      | Suppression direction: `outbound` or `inbound`.                         |
| `kind`   | string | yes      | Value type: `address`, `domain`, or `recipient_key`.                    |
| `value`  | string | yes      | Address, exact domain, or opaque recipient key to suppress.             |
| `source` | string | yes      | Entry source: `operator`, `mailto_token`, `one_click`, or `reply_stop`. |
| `reason` | string | no       | Optional free-text reason recorded with the entry.                      |

```
request(ops="comm.suppression_add(scope=\"outbound\", kind=\"address\", value=\"person@example.com\", source=\"operator\")")
```

Returns the stored entry `{id, scope, kind, value, source, created_by, created_at, reason}`.

### `comm.suppression_list` — Assertive

List live email suppression entries, optionally filtered by scope and kind.

| Param    | Type    | Required | Notes                                                          |
| -------- | ------- | -------- | -------------------------------------------------------------- |
| `scope`  | string  | no       | Optional scope filter: `outbound` or `inbound`.                |
| `kind`   | string  | no       | Optional kind filter: `address`, `domain`, or `recipient_key`. |
| `limit`  | integer | no       | Page size, default 100, maximum 500.                           |
| `offset` | integer | no       | Number of matching entries to skip, default 0.                 |

```
request(ops="comm.suppression_list(scope=\"outbound\")")
```

Returns `{items, limit, offset}`, where each item carries the same fields as
`comm.suppression_add`.

### `comm.suppression_remove` — Commissive

Remove one suppression entry by full UUID. Restricted to the configured maintainer actor.
A non-empty `reason` is required and is recorded in the audit event. Entries whose source
is an opt-out (`mailto_token`, `one_click`, `reply_stop`) also require
`evidence_inbound_message_id`: a full UUID of an authenticated inbound email from the same
address that arrived after the entry was created.

| Param                         | Type   | Required | Notes                                                                                                        |
| ----------------------------- | ------ | -------- | ------------------------------------------------------------------------------------------------------------ |
| `id`                          | uuid   | yes      | Full UUID of the suppression entry.                                                                          |
| `reason`                      | string | yes      | Non-empty reason for removing this entry; included in the audit event.                                       |
| `evidence_inbound_message_id` | uuid   | no       | Full UUID of an authenticated later inbound email from the suppressed address; required for opt-out sources. |

```
request(ops="comm.suppression_remove(id=\"<entry-id>\", reason=\"operator request\")")
```

Returns `{id, removed, audit_event_id}`.

### `comm.withheld_body` — Assertive

Read the original RFC 5322 bytes of a delivered withheld message: an external message whose
body a screening rule replaced with a rule-ID placeholder. Open to the message's recipient
actor (its `to_actor`) and to the configured maintainer actor. Any other caller is refused
before the original is read, and the refusal names neither the sender nor any content. An id
that is not a delivered withheld external message, a quarantine record included, is refused.
Every call, allowed or refused, writes an audit event naming the caller, the message id and
the outcome (`allowed`, `not_found`, `refused_caller`, `refused_not_withheld` or
`original_unavailable`).

| Param | Type   | Required | Notes                                                      |
| ----- | ------ | -------- | ---------------------------------------------------------- |
| `id`  | string | yes      | Short 8-char prefix or full UUID of the delivered message. |

```
request(ops="comm.withheld_body(id=\"<message-id>\")")
```

Returns `{id, size_bytes, original_base64, audit_event_id}`. The response never carries a
content reference. An original larger than the blob store's whole-object read limit is
refused with that limit named, never returned truncated.

### `comm.topic_open` — Commissive

Open a forum topic in the caller's namespace and write its post 1 in one unit. The caller is a
participant whether or not it is listed. Every other participant receives the post as an inbound
message whose subject is `<slug> #1`, or `<slug> #1 (<tag>)` when the post carries a tag. The topic
id is the opening post's outbound id, and every post's `thread_id` is the topic id.

| Param             | Type   | Required | Notes                                                                                                                                                                                                                                                                  |
| ----------------- | ------ | -------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `slug`            | string | yes      | Topic name, unique in the namespace: `^[a-z0-9][a-z0-9-]{0,63}$`, not a value that parses as a UUID, and not 8 or more hex digits alone, which `comm.thread` reads as a message id prefix. A used slug is refused with `topic_slug_taken`.                             |
| `title`           | string | yes      | 1 to 200 characters, none of Unicode general category Cc, Cf, Zl or Zp.                                                                                                                                                                                                |
| `participants`    | array  | yes      | Local actor labels, at most 64 distinct; a repeated label and the caller's own count once. At least one other actor is required, and a topic holds at most 64 current participants with the caller. A transport address is refused with `topic_participant_not_local`. |
| `content`         | string | yes      | Post body. Must not be empty; the size limit is `comm.send`'s.                                                                                                                                                                                                         |
| `tag`             | string | no       | One of `decision`, `question` or `ask`, stored on every copy of the post and shown in its subject.                                                                                                                                                                     |
| `attachments`     | array  | no       | Up to 8 distinct existing blob content references, at most 64 MiB total.                                                                                                                                                                                               |
| `idempotency_key` | string | no       | At most 512 UTF-8 bytes and no U+0000, scoped to the calling actor. A replay of the same request returns the original post and writes nothing; a different request under the key returns `key_conflict`.                                                               |

```
request(ops="comm.topic_open(slug=\"release-plan\", title=\"Release plan\", participants=[\"lambda:a\", \"lambda:b\"], content=\"Proposed order below.\")")
```

Returns `{id, full_id, topic_id, slug, thread_id, number, subject, sent_at, delivered_to, title,
participants}`.

### `comm.post` — Commissive

Write the next numbered post to a forum topic. The caller must be a current participant; any other
caller receives the same `not_found` as an id that names no topic. The post reaches every other
current participant as an inbound message whose subject is `<slug> #<number>`. Numbers are gapless
from 1. A post that loses a race to another post or to a membership change is retried, then refused
with `topic_busy`. `comm.reply` on a post or on any other message in a topic's thread, and
`comm.send` into a topic's thread, are refused with `topic_post`.

| Param             | Type   | Required | Notes                                                                                                                                                                                                    |
| ----------------- | ------ | -------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `id`              | string | yes      | The topic's full UUID or its slug. A value that parses as a UUID is read as a topic id only; a short prefix is not accepted.                                                                             |
| `content`         | string | yes      | Post body. Must not be empty; the size limit is `comm.send`'s.                                                                                                                                           |
| `tag`             | string | no       | One of `decision`, `question` or `ask`, stored on every copy of the post and shown in its subject.                                                                                                       |
| `cites`           | array  | no       | 1 to 16 numbers of earlier posts in the topic, each at least 1 and lower than the new post's number.                                                                                                     |
| `attachments`     | array  | no       | Up to 8 distinct existing blob content references, at most 64 MiB total.                                                                                                                                 |
| `idempotency_key` | string | no       | At most 512 UTF-8 bytes and no U+0000, scoped to the calling actor. A replay of the same request returns the original post and writes nothing; a different request under the key returns `key_conflict`. |

```
request(ops="comm.post(id=\"release-plan\", content=\"Agreed with the order in #1.\", cites=[1])")
```

Returns `{id, full_id, topic_id, slug, thread_id, number, subject, sent_at, delivered_to}`.

### `comm.topic_members` — Declaration

Change a forum topic's participants. The caller must be a current participant. Any participant may
add; a participant may remove itself, and only the opener may remove another. The opener cannot be
removed (`topic_opener_stays`). Adding a current participant or removing an actor that is not one
writes nothing for it and lists it under `unchanged`. At least one of `add` and `remove` must name
an actor, and an actor named in both is refused.

| Param    | Type   | Required | Notes                                                                                                                        |
| -------- | ------ | -------- | ---------------------------------------------------------------------------------------------------------------------------- |
| `id`     | string | yes      | The topic's full UUID or its slug. A value that parses as a UUID is read as a topic id only; a short prefix is not accepted. |
| `add`    | array  | no       | Local actor labels to add, at most 64 distinct.                                                                              |
| `remove` | array  | no       | Actor labels to remove, at most 64 distinct.                                                                                 |

```
request(ops="comm.topic_members(id=\"release-plan\", add=[\"lambda:c\"])")
```

Returns `{topic_id, slug, title, participants, added, removed, unchanged, member_revision}`.

### `comm.topics` — Declaration

Sweep the caller's forum topics. For each topic where the caller is a current participant, the
sweep returns the posts by other participants numbered above the caller's `seen_number`, oldest
first. A topic with no such post has no entry. `enumerated` counts the topics where the caller is
a participant, and `with_posts` counts the entries. Marking a post's inbound copy read moves
`seen_number` to that post's number; it never moves backwards. `seen_number` is a high-water mark:
once a later post is marked read, a lower post left unread stays unread in the inbox but is no
longer returned by the sweep, and `comm.thread` still returns it.

| Param   | Type    | Required | Notes                                                                                                                           |
| ------- | ------- | -------- | ------------------------------------------------------------------------------------------------------------------------------- |
| `limit` | integer | no       | Posts per topic, 1 to 200. Default 20. A post beyond the limit is returned by the next sweep.                                   |
| `tag`   | string  | no       | Return only posts carrying this tag: `decision`, `question` or `ask`.                                                           |
| `ack`   | boolean | no       | Move each topic's `seen_number` to the highest post number the call returned for it. Refused with `tag` (`topic_ack_with_tag`). |

```
request(ops="comm.topics()")
request(ops="comm.topics(ack=true)")
```

Returns `{enumerated, with_posts, topics}`. Each entry is `{id, slug, title, last_number,
seen_number, count, has_more, posts}`, with `acknowledged_through` when `ack=true`.

---

## `schedule` pack — 4 verbs

Time-triggered reminders and deferred verb dispatch. Optional; load with
`KHIVE_PACKS=kg,schedule`. Add `comm` to create reminders.

### `schedule.remind` — Commissive

Create a time-triggered reminder.

| Param     | Type   | Required | Notes                                                                                                |
| --------- | ------ | -------- | ---------------------------------------------------------------------------------------------------- |
| `content` | string | yes      | Non-empty reminder message.                                                                          |
| `at`      | string | yes      | RFC 3339 trigger time, e.g. `"2026-06-01T09:00:00Z"`.                                                |
| `repeat`  | string | no       | `daily`\|`weekly`\|`monthly`, `every:<N><s\|m\|h\|d>` (e.g. `every:15m`), or five-field cron in UTC. |

```
request(ops="schedule.remind(content=\"check PR #600 CI\", at=\"2026-07-05T09:00:00Z\")")
```

### `schedule.schedule` — Commissive

Schedule a future verb dispatch.

| Param    | Type   | Required | Notes                                                               |
| -------- | ------ | -------- | ------------------------------------------------------------------- |
| `action` | string | yes      | One replayable verb call, e.g. `"gtd.assign(title=\"follow up\")"`. |
| `at`     | string | yes      | RFC 3339 trigger time.                                              |
| `repeat` | string | no       | Same recurrence grammar as `schedule.remind`.                       |

```
request(ops="schedule.schedule(action=\"gtd.next(assignee=\\\"agent:docs\\\")\", at=\"2026-07-05T09:00:00Z\")")
```

### `schedule.agenda` — Assertive

List upcoming scheduled events.

| Param   | Type    | Required | Notes                                                                 |
| ------- | ------- | -------- | --------------------------------------------------------------------- |
| `from`  | string  | no       | RFC 3339 window start; omit to start from the earliest pending event. |
| `to`    | string  | no       | RFC 3339 window end; omit for all future events.                      |
| `limit` | integer | no       | Default 20, max 200.                                                  |

```
request(ops="schedule.agenda(limit=10)")
```

### `schedule.cancel` — Declaration

Cancel a scheduled event.

| Param | Type   | Required | Notes                                                                                                                    |
| ----- | ------ | -------- | ------------------------------------------------------------------------------------------------------------------------ |
| `id`  | string | yes      | Complete UUID or unique 8+ hex prefix of the scheduled event. Prefix resolution searches the caller's primary namespace. |

```
request(ops="schedule.cancel(id=\"<event-id>\")")
```

---

## `knowledge` pack — 21 verbs

The knowledge-atom corpus: bulk ingest, TF-IDF + embedding search, domain composition,
section-level review/dispute, and KG-sugar verbs for citing sources. Optional; load
with `KHIVE_PACKS=kg,knowledge`.

### `knowledge.upsert_atoms` — Commissive

Bulk insert or update knowledge atoms by slug.

| Param        | Type            | Required | Notes                                                             |
| ------------ | --------------- | -------- | ----------------------------------------------------------------- |
| `atoms`      | array\<object\> | yes      | `{slug, name, content, tags?, properties?, finalized?}` per atom. |
| `chunk_size` | integer         | no       | Client-side chunking hint, max 5000.                              |

```
request(ops="[{\"tool\":\"knowledge.upsert_atoms\",\"args\":{\"atoms\":[{\"slug\":\"rope\",\"name\":\"RoPE\",\"content\":\"Rotary position embedding...\"}]}}]")
```

### `knowledge.upsert_domains` — Commissive

Bulk insert or update domain groupings of atoms.

| Param     | Type            | Required | Notes                                                     |
| --------- | --------------- | -------- | --------------------------------------------------------- |
| `domains` | array\<object\> | yes      | `{slug, name, description?, tags?, members?}` per domain. |

```
request(ops="[{\"tool\":\"knowledge.upsert_domains\",\"args\":{\"domains\":[{\"slug\":\"attention\",\"name\":\"Attention mechanisms\"}]}}]")
```

### `knowledge.get` — Assertive

Fetch a single atom or domain by full UUID, exact slug, or unique short prefix, in that
order. Exact slug lookup uses the caller namespace; UUID and prefix forms are
namespace-agnostic by-ID reads.

| Param              | Type   | Required | Notes                                                                                                                                                                                                                                                                           |
| ------------------ | ------ | -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `id`               | string | yes      | Atom/domain full UUID, exact caller-namespace slug, or unique 8+ hex UUID prefix.                                                                                                                                                                                               |
| `include_sections` | bool   | no       | Include the atom's sections under a `sections` key (ignored for domains). Each section: `id, atom_id, namespace, section_type, heading, content, content_hash, status, tokens, sort_order, created_at, updated_at`, ordered by `sort_order`, `created_at`, `id`. Default false. |

```
request(ops="knowledge.get(id=\"rope\", include_sections=true)")
```

### `knowledge.list` — Assertive

Paginated listing of atoms or domains. Offset pages are ordered by
`created_at DESC, id DESC`. For stable full-store traversal, start cursor mode
with `after=""`, then reuse each non-null `next_after`; cursor pages are ordered
by `created_at ASC, id ASC` and are not shifted by concurrent inserts.

| Param            | Type            | Required | Notes                                                                                                                       |
| ---------------- | --------------- | -------- | --------------------------------------------------------------------------------------------------------------------------- |
| `type`           | string          | no       | `atom`\|`domain` (default `atom`).                                                                                          |
| `limit`          | integer         | no       | Default 20, max 500.                                                                                                        |
| `offset`         | integer         | no       | Legacy offset pagination; mutually exclusive with `after`.                                                                  |
| `after`          | string          | no       | `""` starts keyset mode; otherwise the full UUID from `next_after`. Missing, wrong-type, and out-of-namespace cursors fail. |
| `fields`         | array\<string\> | no       | Strict non-empty projection. Use `["id","slug"]` for a key-only walk; unrequested content is not selected from storage.     |
| `status`         | string/array    | no       | Atom status filter. Reuse it throughout a cursor walk.                                                                      |
| `exclude_status` | string          | no       | Atom exclusion filter when `status` is absent. Reuse it throughout a cursor walk.                                           |

```
request(ops="knowledge.list(type=\"domain\", limit=50)")
request(ops="knowledge.list(type=\"atom\", fields=[\"id\",\"slug\"], after=\"\", limit=500)")
```

Cursor traversal is live, not a snapshot. Inserts behind an issued boundary
belong to a fresh walk; inserts ahead may extend the current walk. Existing
rows are not shifted, skipped, or duplicated. Responses include machine-readable
`order` and, in cursor mode, `next_after`. Stop when `next_after` is null;
cursor pages carry no `total` (counting is a full scan per page), offset pages do.

### `knowledge.delete_atoms` — Commissive

Soft-delete atoms by slug or ID.

| Param | Type            | Required | Notes                |
| ----- | --------------- | -------- | -------------------- |
| `ids` | array\<string\> | yes      | Atom slugs or UUIDs. |

```
request(ops="knowledge.delete_atoms(ids=[\"stale-atom-slug\"])")
```

### `knowledge.stats` — Assertive

Corpus statistics: atom count, domain count, coverage. No params.

```
request(ops="knowledge.stats()")
```

### `knowledge.index` — Commissive

Backfill atom embeddings.

The response includes `truncation_by_model`, keyed by every model that completed embedding work.
Each truncation value contains `truncated` and `discarded_bytes` counters derived from the actual
embedding outcomes; atom source content remains complete in SQL and FTS.

This verb does not rebuild the FTS indexes. Rebuilding `fts_knowledge`/`fts_sections` is a
whole-database operation independent of the caller's namespace, and the ordinary verb has no
per-caller cost admission to bound it, so that rebuild is reachable only through the
`kkernel reindex` operator CLI (`--rebuild-fts`), which reports the indexes rebuilt, elapsed
time, and the rank-1 integrity-check outcome.

| Param         | Type            | Required | Notes                                                   |
| ------------- | --------------- | -------- | ------------------------------------------------------- |
| `ids`         | array\<string\> | no       | Atom slugs/IDs to index; omit to index all.             |
| `batch_size`  | integer         | no       | Default 500, max 1000.                                  |
| `insert_only` | bool            | no       | Deprecated no-op, accepted for API compatibility only.  |
| `rebuild_ann` | bool            | no       | Rebuild the in-memory Vamana ANN index (default false). |

```
request(ops="knowledge.index(rebuild_ann=true)")
```

### `knowledge.fold` — Assertive

Budget-constrained knapsack selection of scored candidates.

| Param              | Type            | Required | Notes                                                   |
| ------------------ | --------------- | -------- | ------------------------------------------------------- |
| `candidates`       | array\<object\> | yes      | `{id, score, size, content?, category?}` per candidate. |
| `budget`           | integer         | yes      | Token/size budget for the selected set.                 |
| `min_score`        | number          | no       | Default 0.0.                                            |
| `category_weights` | object          | no       | Per-category score multipliers.                         |

```
request(ops="[{\"tool\":\"knowledge.fold\",\"args\":{\"candidates\":[{\"id\":\"a\",\"score\":0.8,\"size\":400}],\"budget\":4000}}]")
```

### `knowledge.search` — Assertive

TF-IDF ranked search over the knowledge corpus with embedding rerank (default when an
embedder is configured). Draft and deprecated atoms are excluded by default. Scores are
request-relative ranking values, not calibrated relevance probabilities. Interpret rank
together with the candidate and score provenance described below.

| Param                 | Type    | Required | Notes                                                                                   |
| --------------------- | ------- | -------- | --------------------------------------------------------------------------------------- |
| `query`               | string  | yes      | Search query text.                                                                      |
| `type`                | string  | no       | `atom`\|`domain` (default both).                                                        |
| `include_drafts`      | bool    | no       | Default false; no-op when `status` is set.                                              |
| `status`              | string  | no       | Exact status filter: `draft`\|`reviewed`\|`deprecated`; overrides `include_drafts`.     |
| `exclude_status`      | string  | no       | Exclude an exact status; only used when `status` unset.                                 |
| `role`                | string  | no       | Agent role hint, prepended to the query for scoring.                                    |
| `limit`               | integer | no       | Default 10, max 100.                                                                    |
| `min_score`           | number  | no       | Default 0.0.                                                                            |
| `weights`             | object  | no       | `{w_name, w_tags, w_content, w_exact_name, w_bigram, expand_discount, coverage_alpha}`. |
| `decompose`           | bool    | no       | Default false; enables query decomposition.                                             |
| `decompose_threshold` | integer | no       | Default 4 non-stop terms to trigger decomposition.                                      |
| `intersection_bonus`  | number  | no       | Default 0.25; score multiplier for multi-sub-query hits.                                |
| `rerank`              | bool    | no       | Default true; embedding rerank; no-op with no embedder configured.                      |
| `rerank_alpha`        | number  | no       | Default 0.7 (TF-IDF-dominant blend).                                                    |

The response is `{results, total, candidate_provenance, ...}`. A genuine FTS miss does
not scan or rank unrelated recent corpus rows. `candidate_provenance.lexical` reports:

- `matched`: eligible lexical candidates were found.
- `exact_name`: FTS found no match, and a query with no scoreable terms recovered an eligible
  atom by its exact normalized slug.
- `no_match`: no lexical match was found in the caller's namespace.
- `filtered`: lexical matches were removed by eligibility, such as kind or status filters.
- `partial_timeout`: a timed-out fetch retains eligible candidates, or decomposed passes
  mix completed and timed-out outcomes.
- `timed_out`: a fetch times out with no retained candidates, or every decomposed pass
  does so. Completing empty terms before a timeout does not make a fetch partial.

These states supplement `degraded.lexical_timeout` and any public timeout details. A lexical
stage timeout does not by itself mean the request's broader read deadline has expired.

Short queries such as `AI` use the pack's import slug convention for this indexed recovery.
A custom slug outside that convention is outside the guarantee. The probe shares the lexical
pass's remaining deadline and namespace, status, and kind filters; a role hint does not change
the raw query used for lookup.

`candidate_provenance.terms_truncated` is `true` when a lexical pass exceeds the request's
shared allowance of 32 distinct expanded terms. The full query and both decomposed passes
draw from the same allowance; a repeated term in a later pass counts again. Admission uses
deterministic spelling order before rarest-first scheduling. Frequency, rowid, eligibility,
and namespace-existence probes all stay within those admitted terms, while retaining their
own row and time limits. The lexical state describes only admitted terms: a match reachable
only through an untested term does not make a truncated miss `filtered`.

`candidate_provenance.fallback` is `ann` only when the returned set has ANN evidence and
no returned result has lexical evidence; otherwise it is `none`, including for an empty
result. Each `knowledge.search` result includes `score_provenance`:

```json
{
  "sources": ["lexical", "ann"],
  "embedding_rerank": true,
  "normalization": "s_over_s_plus_1",
  "calibrated": false
}
```

`sources` is a stable-order subset of `lexical` and `ann`; a hit found by both retains
both labels after RRF fusion. `embedding_rerank` records whether a successful embedding
rerank transformed that result's score. Search monotonically squashes the score with
`s / (s + 1)` before applying its status multiplier and final `min_score` filter. Scores
remain useful for ordering and thresholding within a call, but no fixed numeric band
establishes relevance across queries.

```
request(ops="knowledge.search(query=\"FastAPI JWT middleware\", rerank=true, limit=10)")
```

### `knowledge.suggest` — Assertive

Suggest relevant knowledge domains for a query. Draft/deprecated domain atoms excluded
by default.

| Param   | Type    | Required | Notes                   |
| ------- | ------- | -------- | ----------------------- |
| `query` | string  | yes      | Orientation query text. |
| `role`  | string  | no       | Agent role hint.        |
| `limit` | integer | no       | Default 8, max 100.     |

```
request(ops="knowledge.suggest(query=\"async middleware retry circuit breaker patterns\", role=\"implementer\")")
```

### `knowledge.compose` — Assertive

Compose a markdown briefing from selected knowledge domains and atoms.

| Param        | Type            | Required | Notes                                                     |
| ------------ | --------------- | -------- | --------------------------------------------------------- |
| `domain_ids` | array\<string\> | no       | Domain UUIDs/slugs whose member atoms to include.         |
| `atom_ids`   | array\<string\> | no       | Atom UUIDs/slugs to include directly.                     |
| `query`      | string          | yes      | Reranks the selected atom bodies.                         |
| `namespace`  | string          | no       | Exact namespace for all compose and profile-weight reads. |

```
request(ops="knowledge.compose(query=\"FastAPI JWT middleware validation patterns\", domain_ids=[\"attention\"])")
```

### `knowledge.edit` — Commissive

Upsert sections for an atom without wiping other sections.

The response combines the inline section and atom refresh outcomes in `truncation_by_model` and
includes the standard `warnings` advisory when any model bounded an embedding input. Stored section
and atom content remains complete.

| Param      | Type            | Required | Notes                                                                                                                                                                                                                                                      |
| ---------- | --------------- | -------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `id`       | string          | yes      | Atom UUID or slug.                                                                                                                                                                                                                                         |
| `sections` | array\<object\> | yes      | `[{section_type, content, heading?, sort_order?}]`. `section_type` is a closed enum: `overview`\|`core_model`\|`boundary_conditions`\|`formalism`\|`operational_guidance`\|`examples`\|`failure_modes`\|`expert_lens`. `content` must be >= 80 characters. |

```
request(ops="[{\"tool\":\"knowledge.edit\",\"args\":{\"id\":\"rope\",\"sections\":[{\"section_type\":\"overview\",\"content\":\"Rotary position embedding rotates query/key vectors by an angle proportional to position...\"}]}}]")
```

### `knowledge.import` — Commissive

Validate and ingest atlas markdown file(s) with canonical-frontmatter or stable path identity.

| Param            | Type   | Required | Notes                                                                          |
| ---------------- | ------ | -------- | ------------------------------------------------------------------------------ |
| `path`           | string | yes      | Filesystem path to a `.md` file or bounded directory tree.                     |
| `format`         | string | no       | Only `atlas_md` supported (default).                                           |
| `chunk_strategy` | string | no       | `section` (atom plus section rows) or `atom` (markdown body, no section rows). |

```
request(ops="knowledge.import(path=\"/path/to/atlas/rope.md\")")
```

The verb reads only under the directories listed in `import_roots` in the `[knowledge]` section of
the config. The requested path is resolved, symlinks included, and must lie under a resolved root.
With no roots configured, every path is refused. A path outside every root, or one that cannot be
resolved, gives one message, `import path is not under a configured import root`, so a refusal says
nothing about what exists outside the roots.

```toml
[knowledge]
import_roots = ["/srv/atlas"]
```

Leading delimiter-bounded YAML frontmatter is metadata rather than body content. Its agreeing
`id`/`atlas_id`/`atlas-id` aliases take identity precedence; `name`/`title`, `tags`, nested
`properties`, and other metadata map into atom fields. Without a canonical ID, directory slugs use
normalized root-relative components joined by `--`. Source paths are retained in
`properties.source_path`. Traversal and source validation complete before writes, final-slug and
existing-identity conflicts fail closed, and symlinks are not followed. Root directory symlinks
are rejected with or without a trailing separator. Entry, depth, and file-limit errors include the
exact failing path plus current and configured traversal counts. Successful responses add
`entries_visited`, `files_discovered`, `files_skipped`, `traversal_errors`, `sections_discovered`,
and `sections_skipped` to the existing import counters.

### `knowledge.export` — Assertive

Deterministic snapshot of one namespace's corpus. `format` is optional; `jsonl` is its only value.
The request `namespace` override selects the namespace; without it, the token's primary namespace
is used. Returns `format`, `namespace`, `data` (one JSON object per line, typed `atom`, `domain` or
`section`, sorted by `id` then `type`) and `counts` (`atoms`, `domains`, `sections`). No filesystem
path, no corpus writes.

```
request(ops="knowledge.export(namespace=\"local\")")
```

### `knowledge.challenge` — Commissive

Mark a section as disputed and increment the atom's `dispute_count`.

| Param          | Type   | Required | Notes                                                             |
| -------------- | ------ | -------- | ----------------------------------------------------------------- |
| `atom_id`      | string | yes      | Atom UUID or slug.                                                |
| `section_type` | string | yes      | Section type to challenge.                                        |
| `content_hash` | string | no       | Required when more than one eligible section of that type exists. |
| `reason`       | string | no       | Optional challenge reason.                                        |

```
request(ops="knowledge.challenge(atom_id=\"rope\", section_type=\"formalism\", reason=\"formula sign error\")")
```

### `knowledge.adjudicate` — Commissive

Resolve a disputed section and decrement the atom's `dispute_count`.

| Param          | Type   | Required | Notes                                                             |
| -------------- | ------ | -------- | ----------------------------------------------------------------- |
| `atom_id`      | string | yes      | Atom UUID or slug.                                                |
| `section_type` | string | yes      | Section type to adjudicate.                                       |
| `content_hash` | string | no       | Required when more than one disputed section of that type exists. |
| `resolution`   | string | yes      | `accept` (marks verified) or `reject` (marks reviewed).           |

```
request(ops="knowledge.adjudicate(atom_id=\"rope\", section_type=\"formalism\", resolution=\"accept\")")
```

### `knowledge.learn` — Commissive

Register a concept entity with optional domain and tags.

| Param         | Type            | Required | Notes                            |
| ------------- | --------------- | -------- | -------------------------------- |
| `name`        | string          | yes      | Concept name.                    |
| `description` | string          | no       | Optional description.            |
| `domain`      | string          | no       | Folded into `properties.domain`. |
| `tags`        | array\<string\> | no       | Optional tag list.               |

```
request(ops="knowledge.learn(name=\"GQA\", domain=\"attention\", description=\"Grouped-query attention\")")
```

### `knowledge.cite` — Commissive

Link a concept to the paper or source that introduced it.

| Param        | Type  | Required | Notes                                                                                                |
| ------------ | ----- | -------- | ---------------------------------------------------------------------------------------------------- |
| `concept_id` | uuid  | yes      | Concept entity ID.                                                                                   |
| `source_id`  | uuid  | yes      | Source entity ID; must be `kind=document`, `kind=person`, or `kind=org` (`introduced_by` edge rule). |
| `weight`     | float | no       | Defaults to 1.0.                                                                                     |

```
request(ops="knowledge.cite(concept_id=\"<concept-uuid>\", source_id=\"<paper-uuid>\")")
```

### `knowledge.topic` — Assertive

List concepts filtered by domain or free-text query.

With a non-null `query` (including an empty string), the response contains
`results` and `candidate_window_count`, with no `total`. The count is the number
of candidates remaining after hydration and optional domain filtering, before
truncating output to `limit`. Search requests at most four times the effective
output limit; the count is neither a full matching corpus count nor a pagination
promise. Candidates excluded by the domain filter are not replaced.

Without `query`, or with `query=null`, the response retains `results` and `total`:
`total` counts all matching caller-visible concepts before the output limit.
This branch does not include `candidate_window_count`. Any limit-report fields
retain their own meanings and are independent of both counts.

| Param    | Type    | Required | Notes                                       |
| -------- | ------- | -------- | ------------------------------------------- |
| `domain` | string  | no       | Filter to concepts tagged with this domain. |
| `query`  | string  | no       | Free-text search across name + description. |
| `limit`  | integer | no       | Default 20, max 100.                        |

```
request(ops="knowledge.topic(domain=\"attention\")")
```

### `knowledge.lint` — Commissive

Inspect the caller-visible graph of entities, notes and edges with thirteen built-in hygiene rules,
and optionally apply three guarded repair families. Knowledge corpus atoms, domains and sections are
separate records and stay outside its statistics. Classified Write, including inspection-only and
stats-only calls. Rule table, fix semantics and partial-failure evidence:
[Graph lint](../../crates/khive-pack-knowledge/docs/api/lint.md).

| Param      | Type            | Required | Notes                                                                                                                                                                           |
| ---------- | --------------- | -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `rules`    | array of string | no       | Omit for all 13 built-ins, or a nonempty array of exact IDs. Repeated IDs run once. `["stats-only"]` alone returns exactly `{stats, scope}` and cannot combine with `fix=true`. |
| `fix`      | boolean         | no       | Default `false`. `true` adds `fixes` (per-action `committed`, `conflict` or `unsupported` receipts) and `summary.fixed`. Never merges entities.                                 |
| `severity` | string          | no       | `error`, `warn` (default) or `info`: the minimum severity reported. Statistics always cover the complete observation before fixes.                                              |

Returns `violations`, `summary`, `stats` and `scope`, the namespaces the request read. Each
`dangling-edge` row also carries the state of each endpoint. Nulls, unknown rule IDs, invalid
severities and wrong types are refused.

```
request(ops="knowledge.lint(rules=[\"orphan-entity\", \"dangling-edge\"], severity=\"error\")")
```

### `knowledge.feedback` — Commissive

Record judgments on live knowledge atoms/domains and optionally update section weights.

| Param                  | Type   | Required              | Notes                                                                                                                                                       |
| ---------------------- | ------ | --------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `signal`               | string | one judgment required | `useful`, `not_useful`, or `wrong`; requires `target_id`. Scalar-only feedback does not train sections.                                                     |
| `section_signals`      | object | one judgment required | Non-empty `{section_type: signal}` map. Requires an attributed caller.                                                                                      |
| `target_id`            | string | with `signal`         | Live atom/domain UUID or unique undashed hex prefix of at least 8 characters; KG entity/note IDs and slugs are refused. Optional for section-only feedback. |
| `served_by_profile_id` | string | no                    | Serving profile, ahead of pack configuration and actor/namespace `knowledge_compose` binding. Profile feedback requires an attributed caller.               |

```
request(ops="knowledge.feedback(target_id=\"5b825dc5-8652-4ca8-9c68-4b2f01011673\", signal=\"wrong\", section_signals={\"overview\": \"not_useful\"})")
```

Supplied targets are resolved and recorded in every tier. Sections update the
selected brain profile through a trusted in-process hook, or the namespace-local
prior when no profile resolves. No scalar signal is invented for section-only
calls. Regular `brain.feedback` remains KG-target-only.

The knowledge event commits before profile learning, which may use another
database. A later profile failure reports the committed knowledge event ID and
an unconfirmed profile outcome; inspect before retrying. The error does not
roll back the already-recorded knowledge judgment.

---

## `session` pack — 7 verbs

Cross-provider agent-session continuity records. Optional; load with
`KHIVE_PACKS=kg,session`.

### `session.store` — Directive

Persist an agent-session record as a session note.

| Param                 | Type            | Required | Notes                                                  |
| --------------------- | --------------- | -------- | ------------------------------------------------------ |
| `content`             | string          | yes      | Verbatim transcript or summary content.                |
| `title`               | string          | no       | Stored as `note.name`.                                 |
| `provider`            | string          | no       | Provider label, e.g. `codex`, `claude_code`, `openai`. |
| `provider_session_id` | string          | no       | Provider-native continuity anchor.                     |
| `tags`                | array\<string\> | no       | Stored in `properties.tags`.                           |

```
request(ops="session.store(content=\"...\", provider=\"claude_code\", title=\"pages revamp session\")")
```

### `session.list` — Assertive

List stored sessions newest first.
The default JSON summary's canonical `full_id` goes directly into
`session.resume` or `session.export`. An explicit selection of `full_id`
keeps it in every format, including `auto` and `table`.

| Param      | Type            | Required | Notes                                                                   |
| ---------- | --------------- | -------- | ----------------------------------------------------------------------- |
| `limit`    | integer         | no       | 1–200, default 20.                                                      |
| `offset`   | integer         | no       | Default 0.                                                              |
| `provider` | string          | no       | Exact filter on `properties.provider`.                                  |
| `agent_id` | string          | no       | Exact filter on legacy `properties.agent_id`.                           |
| `since`    | string          | no       | Inclusive RFC 3339 lower bound on session creation.                     |
| `fields`   | array of string | no       | Nonempty selection of row fields. Omission or null keeps ordinary rows. |

`fields` selects summary keys only: `id`, `full_id`, `kind`, `title`,
`provider`, `provider_session_id`, `tags`, `created_at`, `updated_at` and
`namespace`. The `sessions` array, filters, counts, offset and limit keep their
ordinary meanings.

```
request(ops="session.list(provider=\"claude_code\", limit=10)")
```

### `session.resume` — Assertive

Fetch one session's full content by UUID or 8+ hex prefix.

| Param | Type   | Required | Notes                             |
| ----- | ------ | -------- | --------------------------------- |
| `id`  | string | yes      | Full UUID or 8+ hex short prefix. |

```
request(ops="session.resume(id=\"<session-id>\")")
```

### `session.export` — Assertive

Serialize one stored session as json or markdown.

| Param    | Type   | Required | Notes                               |
| -------- | ------ | -------- | ----------------------------------- |
| `id`     | string | yes      | Full UUID or 8+ hex short prefix.   |
| `format` | string | no       | `json`\|`markdown`, default `json`. |

```
request(ops="session.export(id=\"<session-id>\", format=\"markdown\")")
```

### `session.search` — Assertive (dependency gated)

Search mirrored message text within the request's resolved tenant scope. The
public handler currently refuses until transcript deletion and resume/export
continuity support are available. Serving multiple principals also requires
authenticated connection identity.

| Param    | Type    | Required | Notes                                                         |
| -------- | ------- | -------- | ------------------------------------------------------------- |
| `query`  | string  | yes      | Words to match in mirror text.                                |
| `limit`  | integer | no       | 1–200, default 20.                                            |
| `since`  | string  | no       | Inclusive RFC 3339 message creation lower bound.              |
| `source` | string  | no       | Exact source; `unknown` returns migration orphans when named. |
| `cwd`    | string  | no       | Exact session working directory.                              |

The `namespace` and `account` fields are not parameters. The [identity and scope contract](../../crates/khive-pack-session/docs/api/adr117a-identity.md)
specifies the scoped key, migration, and search result identity.

### `session.stats` — Assertive

Report database-wide row counts and allocated bytes for session mirror tables,
plus database-file and WAL sizes. Requires SQLite `dbstat`. See the
[maintenance contract](../../crates/khive-pack-session/docs/api/session-maintenance.md).

### `session.vacuum` — Commissive

Run explicit SQLite compaction. The result reports `ok: true` once VACUUM
commits. Before/after byte and page figures are returned when the post-commit
read succeeds; if the request read deadline expires during VACUUM, the after
figures are `null` with `post_vacuum_metrics_status:
"unavailable_after_commit"`. See the [maintenance contract](../../crates/khive-pack-session/docs/api/session-maintenance.md).

---

## `exec` tree manifests

The exec pack uses immutable `khive-tree/v1` manifests, also consumed by Git tree
operations. See [ADR-181](../adr/ADR-181-exec-verb-sandboxed-run.md) for run and
sandbox semantics.

### `exec.tree`, `exec.tree_get`, `exec.tree_put`, `exec.tree_diff`

| Verb             | Parameters                                                                                    | Result                           |
| ---------------- | --------------------------------------------------------------------------------------------- | -------------------------------- |
| `exec.tree`      | `entries: [{path, ref, mode}]`                                                                | `{tree}`                         |
| `exec.tree_get`  | `tree`                                                                                        | `{tree, entries}`                |
| `exec.tree_put`  | `tree`, nonempty `edits: [{path, ref\|content\|delete, mode?, recursive?}]`, `changed_limit?` | `{tree, base, entries, changed}` |
| `exec.tree_diff` | `base`, `head`, `changed_limit?`                                                              | `{base, head, changed}`          |

Entry modes are decimal `644` (file), `755` (executable file) or `120000`
(symlink). A symlink's blob holds its literal target bytes, without an added
newline or normalization. Entry paths must be relative and normalized, with no
duplicates or entries below a file or symlink path. Empty `entries` is an empty
tree. The schema string remains `khive-tree/v1`; existing file-only manifests
remain valid.

A put edit supplies exactly one of `ref`, `content` (UTF-8 text), or
`delete: true`. Use `ref` for arbitrary target bytes. Its optional mode preserves
an existing mode or defaults to `644` for a new path; deletes cannot carry a mode.
Retargeting a link or switching between a symlink and a file is `modified`.
Unsupported modes, duplicate edit paths and deletion of a missing path refuse
the call without publishing a new tree.

An edit `{path, delete: true, recursive: true}` removes every entry under the
directory `path`, matched by path component (`dir` never removes `dir2`); a link
under it is removed as an entry and not followed. It refuses when nothing is
under the directory, when the path is a file, and beside any other edit under
it. A plain delete of a directory refuses and names `recursive`.

The change list of `exec.tree_put`, `exec.tree_diff`, `exec.run`,
`exec.receipt` and `exec.runs` is bounded: at most `changed_limit` changes
(default 1000, at most 10,000; a larger value refuses) and 262,144 bytes of its
JSON-lines form, one bound across a whole `exec.runs` reply. Beside it,
`changed_count` is the full length, `changed_truncated` says whether the reply
was cut, and `changed_ref` names a blob holding the full list as JSON lines,
read in slices with `blob.get` and `range`. See ADR-181 Amendment 18.

`exec.run` materializes real symlinks, including absolute or escaping targets.
Seatbelt constrains access to resolved targets; `declared_write_paths` names
tree-relative paths and does not expand sandbox access. Capture records link
targets without following them, never descends through directory symlinks, and
reports link additions, retargeting, removal and mode changes in `changed`.
Sockets, FIFOs and devices remain skipped.

`git.diff(input_kind="trees")` preserves symlink mode `120000` and target blobs,
so its patches use Git's native symlink and file-conversion representation.
This does not change the separate `git.checkout` symlink-refusal contract.

---

## `git` pack — 40 verbs

The entries below cover the ingest and write surface; the dev-loop verbs
(`git.checkout`, `git.diff`, `git.gates`, `git.receipts`, `git.reconcile`, `git.status`,
`git.log`, `git.is_ancestor`, `git.init`, `git.pr_open`, `git.pr_review`, `git.pr_merge`, `git.pr_state`, `git.pr_list`, `git.issue`, `git.issue_list`, `git.issue_open`, `git.issue_comment`, `git.issue_close`, `git.fetch`, `git.pr_edit`, `git.pr_close`, `git.pr_comment`, `git.check_cancel`, `git.check_rerun`, `git.pr_ready`, `git.pr_update_branch`, `git.merge`, `git.check_log`, `git.check_runs`, `git.runs`, `git.run_jobs`, `git.job_log`, `git.branch_delete`) are specified in
ADR-182 and its amendments.

Git-history ingester plus a hardened write surface (ADR-088,
[ADR-088 Amendment 1](../adr/ADR-088-amendment-1-git-digest.md),
[ADR-088 Amendment 2](../adr/ADR-088-amendment-2-anchor-identity.md), ADR-108).
Optional; load with `KHIVE_PACKS=kg,git`. Also registers the `commit` /
`issue` / `pull_request` note kinds, used by `git.digest` below and by the `kkernel
git-ingest` CLI (both drive the same underlying ingest core, so ingest enrichment —
readable `name`s, `Closes #N` reference edges, parent→child commit `precedes` edges —
applies identically either way).

### `git.digest` — Commissive

Walk a local repository path or clone/fetch a remote `https://` URL, then ingest commits
and (when source-bound `gh repo view <owner/repo>` resolves the GitHub repository derived
from the canonical source or local `origin`) issues and pull requests as provenance notes,
resolving or auto-creating the repo-anchor
`project` entity. Bounded and cursor-resumable: call again with the same
`source`/`project` while the response's `done` field is `false`.

| Param       | Type            | Required | Notes                                                                                                                                                                                                                                                                                                                                 |
| ----------- | --------------- | -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `source`    | string          | yes      | A local filesystem path (must contain `.git`) or an `https://` URL. Any `https` host is accepted; issue/PR work requires a successful source-bound GitHub probe, otherwise the pass degrades to commits-only with structured skips. `ssh://`, `git://`, `http://`, and scp-shorthand (`user@host:path`) sources are rejected.         |
| `project`   | string          | no       | UUID or 8+ hex prefix of the repo-anchor `project` entity. When absent, resolution is slug-first through `properties.repo_slug`, then exact and normalized `properties.repo_url` reconciliation; a new anchor is created only when no identity evidence matches. Names are never a match key. See `project_id` and `project_created`. |
| `max_items` | integer         | no       | Bounded work for this call, counted across commits + issues + PRs (default 500, clamped to 1..=2000). Cursor-resumable: call again while the response's `done` field is `false`.                                                                                                                                                      |
| `include`   | array\<string\> | no       | Which record kinds to ingest this call: any of `commits` \| `issues` \| `pull_requests` (default: all three).                                                                                                                                                                                                                         |

```
request(ops="git.digest(source=\"https://github.com/org/repo\", max_items=500)")
```

The verb reads only the sources the config's `[git_digest]` section names. A local path is
resolved, symlinks included, and must lie under a resolved `local_roots` entry; a remote must
name the same repository as a `remotes` entry once the trailing `/` and `.git` are removed and
the host is lowercased. Each `remotes` entry is a full `https://host/owner/repo` URL and admits
only that repository; configuration validation refuses an owner, a host or a pattern. Both
lists are empty by default, which refuses every source. Every source outside the lists gives one
message, `source ... is not a configured git.digest source`,
and that check runs before the path is read.

```toml
[git_digest]
local_roots = ["/srv/repos"]
remotes = ["https://github.com/org/repo"]
```

The result includes `writes_refused`, a per-call count of record writes blocked by the
secret gate, and `write_refusals`, one safe structured diagnostic per refusal. Each
diagnostic names the attempted `verb`, the provenance `record_kind` and natural
`record_key`, plus the detector and a masked excerpt; rejected content is never returned.
Because a digest continues after a per-record refusal, callers that require a clean run
should assert `writes_refused == 0` in addition to waiting for `done == true`.

Per-source coverage is machine-readable via `sources` and `history_exhausted`. Every
source requested by `include` reports one of `completed`, `stopped_early` (with a
`reason`: budget exhausted, incomplete `gh` paging window, or a frozen cursor), or
`skipped` (with a `reason`: budget exhausted before the source was reached, `gh` CLI
absent, or a `gh` failure) — so "this repo has no issues/PRs" is distinguishable from
"issues/PRs were never reached" without parsing `warnings[]`. `history_exhausted` is
`true` only when every requested source completed: it separates "the walk visited
everything" from "the walk stopped before the end", a distinction `done`'s
budget-cursor semantics do not carry.

`gh_available` is `true` only after the probe explicitly targets and returns the
`owner/repo` derived from the canonical source or configured `origin`; every list call
pins that value with `--repo`. Argument-less repository selection is never used, so an
alternate remote selected by `gh repo set-default` cannot redirect ingestion. It is `false`
for an absent, unauthenticated, or repository-incompatible `gh`, and `null`
when neither issues nor pull requests were requested. A failed probe marks
each requested remote source `skipped` and does not expose `gh` stderr.

Every successful response also carries `receipt_id`, the UUID of a durable
schema-v2 audit event whose `payload.result` is the exact complete response
and whose target is `project_id`. The runtime appends this receipt before
returning. `git.digest` is `AlwaysVerbose`, so omitted/default MCP presentation
still returns the full UUID and exact stored result. If persistence cannot be
confirmed, the call returns `git_digest_receipt_persist_failed` and warns that
writes may already have committed instead of returning an unqualified success. If malformed handler
output prevents receipt construction, the runtime still appends one generic
Error audit when the gate audit and event store are available.

For response-loss recovery, record `request_started_at_us` before dispatch. One recovery
attempt freezes `since=request_started_at_us.saturating_sub(1)` and
`until=recovery_query_time_us + 1`; event-list bounds are strict
`created_at > since AND created_at < until`. Query with top-level
`presentation="verbose"` and otherwise-identical filters at offsets 0, 1000, 2000, …:

```text
request(
  presentation="verbose",
  ops="list(namespace=\"<original namespace>\", kind=\"event\", event_kind=\"audit\", verb=\"git.digest\", since=<since>, until=<frozen until>, limit=1000, offset=<offset>)"
)
```

Advance by the returned row count and stop only on a page shorter than 1000. The frozen
upper bound prevents newly completed receipts from shifting newest-first offsets. Match
`payload.result.project_id` and, when available, `payload.resource.request_id`; the exact
report is `payload.result`. Explicit namespace constrains this multi-record discovery to
the digest's attribution namespace. Under `AllowAllGate`, `get(id=<event id>)` remains
namespace-agnostic per ADR-007; repeating namespace can provide Gate/routing context but
does not make the by-ID storage lookup namespace-filtered. A namespace-less `list` uses
the caller's configured visible-namespace scope, not an isolation guarantee.

`request_id` groups an entire request, not an individual operation. Batch and chain
members therefore share it. Enumerate all matching receipt rows and treat each event's
`receipt_id` plus `payload.result` as the operation-unique recovery record. If one request
contains multiple digests for the same project, event order does not identify their input
positions; inspect every result, or issue one digest per request when one-to-one mapping is
required. If the client timed out before the daemon finished,
the receipt appears only when that pass completes; restart at offset zero with a newly
frozen `until` on a later attempt rather than
treating temporary absence as proof that nothing committed.

There is no 300-second `git.digest` or daemon-side dispatch deadline. The
observed 300,000 ms bound is the MCP client's request default, so large
`max_items` values can outlive a particular caller's wait while the daemon
continues the pass. The durable receipt is the recovery contract; the item
bound is not silently clamped to a transport-specific duration.

### `git.ingest_cursor` — Assertive

Reads the stored ingest cursor and checkpoint for a `project` and source kind in one
snapshot. Values are exact opaque strings, not a completion receipt or a guarantee of
resumability; oversized values are explicitly omitted. No ingest, remote access, or cursor
writes (ADR-088 Amendment 1).

### `git.commit` / `git.branch` / `git.update_ref` / `git.push` — Commissive (ADR-108)

Thin write verbs that shell to system git (`std::process::Command::args`, no shell
interpolation). Branch/ref names, remotes, messages, and authors are validated before they
enter fixed argv shapes. Commit paths are bounded, repository-relative, traversal-free,
and internally converted to Git literal pathspecs, so characters such as `*`, `?`, brackets,
Unicode, and caller text such as `:(top)` remain literal filename text. `force` on
`git.push` is always rejected when `true` — no policy or argument combination authorizes a
force-push through this surface.

The handler-level `[git_write]` allowlist is mandatory and independent of Gate policy
(ADR-018). With no `[[git_write.allowed]]` entries, all four write verbs deny every request,
including under `AllowAllGate`. Repository paths are compared after canonicalization, so an
entry names exactly one real repository; branch patterns are exact names or a glob containing
at most one `*` wildcard.

```toml
[[git_write.allowed]]
repo = "/abs/path/repo"
branches = ["main", "feat/*", "release-*"]

[[git_write.allowed]]
repo = "/abs/path/other"
access = "read"
```

A row with `access = "read"` names a repository and no branches (ADR-108 Amendment 2). It
admits the verbs that change neither the repository nor its remote: `git.checkout`,
`git.diff`, `git.status`, `git.log`, `git.gates`, `git.pr_state`, `git.pr_list`, `git.issue`,
`git.issue_list`, `git.check_log`, `git.check_runs` and `git.reconcile`. Every
other verb refuses on it with `repo_read_only`. A row without `access` is a write row, which
also admits every read.

| Verb         | Param     | Type            | Required | Notes                                                                                                                                                                          |
| ------------ | --------- | --------------- | -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `git.commit` | `repo`    | string          | yes      | Absolute local path to a git repository (must contain a `.git` entry).                                                                                                         |
|              | `message` | string          | yes      | Commit message, passed as a single `-m` argument value.                                                                                                                        |
|              | `paths`   | array\<string\> | no       | Relative paths to stage and scope the commit to. Absent commits everything currently staged/modified in tracked files (`git commit -a`) — never auto-adds new untracked files. |
|              | `author`  | string          | no       | Override the commit author, e.g. `"Name <email>"`.                                                                                                                             |
| `git.branch` | `repo`    | string          | yes      | Same as above.                                                                                                                                                                 |
|              | `name`    | string          | yes      | New branch name.                                                                                                                                                               |
|              | `from`    | string          | no       | Ref or SHA to branch from. Absent uses the repo's current HEAD.                                                                                                                |
| `git.push`   | `repo`    | string          | yes      | Same as above.                                                                                                                                                                 |
|              | `branch`  | string          | yes      | Branch to push.                                                                                                                                                                |
|              | `remote`  | string          | no       | Remote to push to (default `origin`).                                                                                                                                          |
|              | `force`   | bool            | no       | Always rejected when `true` (ADR-108 hard rule 1) — present only so an explicit `force=true` request fails loudly instead of being silently ignored.                           |

```
request(ops="git.commit(repo=\"/abs/path/repo\", message=\"fix: thing\") | git.push(repo=\"/abs/path/repo\", branch=\"main\")")
```

---

### `git.update_ref` — Commissive

Move an existing branch to an existing commit with an exact expected-head compare. The
`[git_write]` repository and branch allowlist and Gate policy apply before the repository is touched.
`expected` is required and must be the exact 40-hex current head; either hex case is accepted.
`to` must be the full object id of an existing commit; branch names, tags, trees, unknown ids,
and the zero object id refuse. `require_fast_forward`
defaults to true. The expected-head compare, ancestry check, and ref
compare-and-swap run while holding the same per-repository write lock. The result includes the
observed `from`, requested `to`, whether the move was a fast-forward, and `receipt_id`. An optional
`reason` is stored with the receipt.

| Param                  | Type    | Required | Notes                                                 |
| ---------------------- | ------- | -------- | ----------------------------------------------------- |
| `repo`                 | string  | yes      | Absolute local path to an allowlisted git repository. |
| `branch`               | string  | yes      | Existing branch to move.                              |
| `to`                   | string  | yes      | Full 40-hex object id of an existing commit.          |
| `expected`             | string  | yes      | Exact 40-hex current branch head.                     |
| `require_fast_forward` | boolean | no       | Defaults to true.                                     |
| `reason`               | string  | no       | Operator note stored with the receipt.                |
| `session_id`           | string  | no       | Session label copied to the receipt.                  |

## `code` pack — 7 verbs

Deterministic source-code map ingest (ADR-085 Amendment 2, PR #1039). Loaded by default;
set `KHIVE_PACKS=kg,code` to select only the base and code packs. Also registers the
`finding` note kind used by the `kkernel code-ingest` admin CLI's `findings.json` batch
ingest (not reachable via this MCP verb surface).

### `code.list`, `code.search`, `code.deps` — Assertive

Read an operator-registered code map by name through the shared read-only registry.
No verb accepts a database path. Register maps with `code_map_root` and `[[code_maps]]`
configuration as described in [ADR-139](../adr/ADR-139-code-map-read-access.md).

| Verb          | Required       | Optional                                                                                   | Result                                       |
| ------------- | -------------- | ------------------------------------------------------------------------------------------ | -------------------------------------------- |
| `code.list`   | `map`          | `kind`, `project_id`, `cursor`, `limit` (1–500, default 100)                               | `map`, `items`, `next_cursor`                |
| `code.search` | `map`, `query` | `kind`, `project_id`, `cursor`, `limit` (1–200, default 20)                                | `map`, `items` with `score`, `next_cursor`   |
| `code.deps`   | `map`, `id`    | `direction` (default `both`), `max_depth` (1–10, default 2), `limit` (1–1000, default 200) | `map`, `root`, `nodes`, `edges`, `truncated` |

All reads expose only live projects and module/function/datatype/interface concepts.
List and search items contain `id`, `kind`, `name`, and nullable `project_id`; project
rows return null, while code rows follow live containment edges to their project.
List orders by name then id. Search uses a non-empty literal, case-insensitive name
query: exact matches precede prefixes, then interior matches, with id breaking ties.
Cursors bind the map registration and every filter; stale or malformed tokens fail.

Dependencies follow every live local `depends_on` scope, including normal/dev/build.
Direction accepts `incoming`, `outgoing`, or `both`. Nodes order by breadth-first
depth then id, counting the root against the node limit. `truncated` identifies
omitted reachable nodes within the requested depth; all dependency edges between
returned nodes are retained. Unknown maps, missing roots and invalid bounds fail
explicitly. Map paths never appear in responses.

```text
code.list(map="workspace", kind="project", limit=500)
code.search(map="workspace", query="parser", limit=20)
code.deps(map="workspace", id="<project-id>", direction="incoming", max_depth=1)
```

### `code.coupling`, `code.health`, `code.cycles` — Assertive

Analyze one registered code map (ADR-085 Amendment 4, ADR-139). `map` is required: a
registered map name, resolved as `code.deps` resolves it; filesystem paths and a `db`
argument are refused, and no verb creates a file or runs migrations.

| Verb            | Required | Optional                                                              | Result                                                                                                             |
| --------------- | -------- | --------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------ |
| `code.coupling` | `map`    | `level` (`module` default, or `project`), `top_n` (1–500, default 50) | Ranked live module edge degrees, or distinct project dependency neighbors                                          |
| `code.health`   | `map`    | `top_n` (1–100, default 10)                                           | One coherent snapshot: kind and relation counts, coupling outliers, zero-incoming candidates and cyclic components |
| `code.cycles`   | `map`    | `limit` (1–100, default 20), `max_members` (1–1000, default 100)      | Cyclic module components, self-loops included, with full `member_count` and bounded members                        |

See `crates/khive-pack-code/docs/api/analysis.md` for the result fields.

### `code.ingest` — Commissive

Walk a source folder and ingest L1 manifest-declared dependency edges
(`Cargo.toml` / `pyproject.toml` / `package.json`) plus L1.5 regex-based import-scan
module and project edges, into a dedicated map database — never the shared production
graph. A folder with no governing manifest anywhere above its source files still
ingests, using the basename of the ingested folder as its `source_project` identity.
Idempotent: entity and edge ids are `uuid5`-derived from identity, so re-ingesting the
same path upserts rather than duplicates, and a synchronous re-resolve pass
materializes edges for any import that only resolves once a later-scanned file's module
becomes known.

| Param       | Type            | Required | Notes                                                                                                                                                                                                                                        |
| ----------- | --------------- | -------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `path`      | string          | yes      | Folder to ingest — a monorepo subtree (a single crate/package) is first-class, not a special case of whole-repo ingest.                                                                                                                      |
| `db`        | string          | no       | Target map database path. Defaults to `<path>/.khive/code-map.db`. The shared production database — its default `$HOME/.khive/khive.db` location and the calling server's actual configured database — is always rejected, with no override. |
| `languages` | array\<string\> | no       | Restrict ingest to a subset of `rust` \| `python` \| `typescript`. Omission accepts all three; the success report lists only languages observed under `path`.                                                                                |
| `tiers`     | array\<string\> | no       | Select any of `l1` \| `l1.5` \| `l2`. Defaults to L1 and L1.5; L2 is opt-in and currently scans Rust sources only.                                                                                                                           |

```
request(ops="code.ingest(path=\"/repo/crates/my-crate\")")
```

The verb reads and writes only under the roots the config's `[code_ingest]` section names. The
source `path` is resolved, symlinks included, and must lie under a resolved `roots` entry; an
explicit `db` must have its nearest existing ancestor directory under one as well. The list is
empty by default, which refuses every call. A path outside every root and one that cannot be
resolved give one message, `path ... is not under a configured code.ingest root` (or `db ...`),
and that check runs before the source is read or the target is created.

```toml
[code_ingest]
roots = ["/srv/code"]
```

The argument object is closed: unknown names are rejected before filesystem or database access.
The success report's sorted `languages` array describes languages observed by a selected tier,
rather than echoing the caller's filter. It also includes `fts_indexed`, the number of entity
documents written to the map's full-text index. Entity and FTS writes are a single success
postcondition for this verb: an FTS failure makes the ingest fail rather than returning a
structurally populated but unsearchable map.

The map database uses the ordinary khive schema. To explore it with the generic KG read verbs,
select it as a backend in a dedicated config:

```toml
[[backends]]
name = "main"
kind = "sqlite"
path = "/absolute/path/to/code-map.db"
```

```sh
kkernel exec --config /absolute/path/to/code-map.toml \
  'search(kind="entity", query="my-crate")'
kkernel exec --config /absolute/path/to/code-map.toml \
  'resolve(refs=["my-crate"])'
```

Use `--config` without `--db` for this read path. With `[[backends]]` configured, a conflicting
concrete `--db` override is refused; `:memory:` remains an explicit ephemeral override, and a path
that canonically matches the declared `main` backend is normalized as a no-op. A warning that a
daemon has a different configuration and local fallback is required is expected and prevents
accidentally serving the production database. `kkernel code-audit` is the distinct policy-driven
reporting surface over a code-map database.

---

## `blob` pack — 9 verbs

Content-addressed binary object storage, sequential uploads and server file transfers
(ADR-111, ADR-173). Optional; load with `KHIVE_PACKS=kg,blob`. Registers no note or
entity kinds. A normal file-backed boot installs a default `FsBlobStore` rooted
beside the database file even with no `[storage.blob]` section in `khive.toml` and
no `KHIVE_BLOB_ROOT` set; the storage and upload verbs stay
unconfigured (erroring until a backend is installed) only when the server boots against
an in-memory backend, which has no directory to default a root beside.

Staged uploads currently use `FsBlobStore`; S3 supports the existing whole-object
operations but returns `Unsupported` when new staging is required. The known-reference
shortcut in `blob.begin` can return an existing object without staging. `blob.put` and
all four upload verbs refuse on a read-only runtime.

`blob.import` and `blob.export` are disabled by default. Before starting the
server, enable them by setting `file_transfers = true` in the `[blob]` section of
`khive.toml`, or set `KHIVE_FILE_TRANSFERS=1` (exactly `1`). When disabled, both
refuse with `InvalidInput` and instructions to enable server file transfers.
Both also refuse on a read-only runtime and require disjoint canonical import
and export roots. Paths refer to the server's filesystem. See
[Server file transfers](../../crates/khive-pack-blob/docs/api/file-transfers.md)
for confinement, upload cleanup and filesystem limits.

### `blob.put` — Commissive

Store bytes (base64) in the content-addressed blob store; returns the BLAKE3
`ContentRef`. Idempotent: identical content returns the same ref without a re-write.

| Param   | Type   | Required | Notes                                                                                                   |
| ------- | ------ | -------- | ------------------------------------------------------------------------------------------------------- |
| `bytes` | string | yes      | Base64-encoded object content. Decoded size is capped at 64 MiB per call (ADR-111's v1 object ceiling). |

### `blob.get` — Assertive

Read an object by `content_ref`. By default the response contains base64 `bytes`, with
an optional byte `range`. Set `as="text"` to return `text` after decoding the entire object
as UTF-8; invalid UTF-8 is refused. The store does not retain an object media type. A text
read can select lines, characters, or both: line selection comes first, then character
selection. Lines retain their newline terminators; empty text has no lines, and a final
newline does not add an empty line. Characters are Unicode scalar values. A byte range
cannot be combined with text mode, and text ranges require text mode. A supplied range is
returned with its actual selected length; `size` is always the whole object's byte size.

Metadata preflight rejects an object reported above the 64 MiB ceiling before hydration;
the backend's streaming actual-byte bound remains authoritative when metadata is stale or
false-small. Responses must fit the daemon's IPC frame cap. Concurrent `blob.get` hydration
is bounded by the runtime's shared weighted raw-byte admission; range responses still
hydrate and verify the complete object before slicing.

| Param         | Type   | Required | Notes                                                                                   |
| ------------- | ------ | -------- | --------------------------------------------------------------------------------------- |
| `content_ref` | string | yes      | 64-char lowercase-hex BLAKE3 content reference returned by `blob.put` or `blob.commit`. |
| `range`       | object | no       | Base64 reads only: `{offset, length}` in bytes.                                         |
| `as`          | string | no       | Set to `text` for UTF-8 text.                                                           |
| `line_range`  | object | no       | Text reads only: `{offset, length}` in lines, before character selection.               |
| `char_range`  | object | no       | Text reads only: `{offset, length}` in Unicode scalar values, after line selection.     |

Range offsets and lengths are non-negative integers. An omitted offset defaults to zero;
a null offset is invalid. An omitted or null length selects through the end. A range whose
offset exceeds the available selection is refused; a length past its end is clipped.

### `blob.stat` — Assertive

Report whether an object exists and its size, answered by a single metadata read with
no bytes hydrated.

| Param         | Type   | Required | Notes                                                                                   |
| ------------- | ------ | -------- | --------------------------------------------------------------------------------------- |
| `content_ref` | string | yes      | 64-char lowercase-hex BLAKE3 content reference returned by `blob.put` or `blob.commit`. |

### `blob.import` — Commissive

Stream a regular file beneath the server import root into the blob store, at
most 64 MiB. Returns `{content_ref, size}` and, when supplied, `media_type`, never
file bytes. Import uses the staged-upload manager and requires a backend that
supports staging.

| Param        | Type   | Required | Notes                                                                                                                           |
| ------------ | ------ | -------- | ------------------------------------------------------------------------------------------------------------------------------- |
| `path`       | string | yes      | Server file relative to `~/.khive/imports` or absolute beneath its canonical root. `KHIVE_IMPORT_FROM_ROOT` overrides the root. |
| `media_type` | string | no       | Optional media type echoed in the receipt; it is not persisted for the object.                                                  |

### `blob.export` — Commissive

Verify an existing object, at most 64 MiB, and atomically write it beneath the
server export root using the `save_to` path policy. Returns `{path, size}`, with
the resolved destination path and verified byte length, never file bytes. An
existing regular destination is replaced only by the complete file.

| Param         | Type   | Required | Notes                                                                                                                              |
| ------------- | ------ | -------- | ---------------------------------------------------------------------------------------------------------------------------------- |
| `content_ref` | string | yes      | 64-character lowercase-hex BLAKE3 reference to an existing object.                                                                 |
| `path`        | string | yes      | Server destination relative to `~/.khive/exports` or absolute beneath its canonical root. `KHIVE_SAVE_TO_ROOT` overrides the root. |

### `blob.begin` — Declaration

Begin an upload with a declared total size. A new upload returns
`{upload_id, part_limit, next_index}`: `upload_id` is a 32-character lowercase-hex
string, `part_limit` is the integer maximum decoded bytes per part, and `next_index`
starts at integer `0`. If the supplied reference already exists, return
`{content_ref, size}` with its stored integer byte length and no `upload_id` or staging object.

| Param         | Type    | Required | Notes                                                                                                           |
| ------------- | ------- | -------- | --------------------------------------------------------------------------------------------------------------- |
| `size`        | integer | yes      | Non-negative declared byte length, at most 64 MiB (67,108,864 bytes). Zero is allowed.                          |
| `content_ref` | string  | no       | Optional 64-character lowercase-hex BLAKE3 reference. Checked for existence now and against the hash at commit. |

Use the returned `part_limit`; it currently equals 780,288 bytes, derived from the
smaller of the request-parser and daemon-frame caps with an 8192-byte reserve for
request fields. Upload IDs are capabilities held in process memory, with no actor
ownership restriction or restart recovery. After a daemon restart, begin again.

Each loaded upload manager allows 128 staged uploads in total and 16 per originating
actor by default. `KHIVE_BLOB_UPLOAD_MAX_ACTIVE` and
`KHIVE_BLOB_UPLOAD_MAX_PER_ACTOR` accept positive integer overrides; invalid values
warn and use their defaults. Reaching either ceiling refuses `blob.begin` with
`InvalidInput` naming that ceiling. Pending creation and uploads awaiting successful
cleanup occupy slots; successful commit or cleanup releases them. Cancelling the
begin request does not cancel admitted creation: its upload remains tracked until
expiry. The existing-reference shortcut uses no slot and remains available when
the ceiling is full. These limits apply per process, not as a shared disk quota.

On Windows and other non-Unix systems, filesystem staging requires trusted local
write access to the blob root, its contents and its ancestor directories. The
path checks do not prevent a local writer from swapping a junction or reparse
point between validation and use. See the
[filesystem platform limits](../../crates/khive-pack-blob/docs/design.md#filesystem-platform-limits).

### `blob.put_part` — Declaration

Append one part and return `{next_index, received_bytes}`, both non-negative integers.
Parts start at index `0` and proceed sequentially.

| Param       | Type    | Required | Notes                                                                                   |
| ----------- | ------- | -------- | --------------------------------------------------------------------------------------- |
| `upload_id` | string  | yes      | 32-character lowercase-hex capability returned by `blob.begin`.                         |
| `index`     | integer | yes      | Non-negative next part index, or the last accepted index for an identical tail retry.   |
| `bytes`     | string  | yes      | Base64-encoded part with decoded length at most `part_limit`. An empty part is allowed. |

An identical resend of the last accepted part returns the same counters without
appending or refreshing the idle clock. A tail resend with different decoded length
or bytes is refused and aborts the upload. Other out-of-order indices are refused
with `InvalidInput` without advancing the upload. A next part crossing the declared
total aborts it; a part exceeding only `part_limit` is refused while preserving the
upload. Invalid base64 is refused before appending.

Unknown or consumed IDs return `unknown upload`. With no new part for 3600 seconds
after begin or the last accepted new part, `blob.put_part` and `blob.commit` discard
the expired upload and return `unknown upload`. The daemon also sweeps idle staging
every 600 seconds. `KHIVE_BLOB_UPLOAD_IDLE_SECS` and
`KHIVE_BLOB_UPLOAD_SWEEP_INTERVAL_SECS` accept positive integer seconds; invalid
values warn and use their defaults. Tail retries do not extend the idle bound.

### `blob.commit` — Declaration

Publish a complete upload and return `{content_ref, size}`: a 64-character lowercase-hex
BLAKE3 string and the integer byte length. Success consumes the upload ID, including
when the content already exists; the result has no deduplication flag.

| Param       | Type   | Required | Notes                                                           |
| ----------- | ------ | -------- | --------------------------------------------------------------- |
| `upload_id` | string | yes      | 32-character lowercase-hex capability returned by `blob.begin`. |

The received length must equal the declared `size`. An incomplete commit is refused
with `InvalidInput` and leaves the upload available for further parts. A mismatch
with the optional expected `content_ref` aborts the upload. Unknown, consumed, or
expired IDs return `unknown upload`.

### `blob.abort` — Declaration

Discard staged bytes and invalidate the upload ID. Success returns `{aborted: true}`.
Unknown or already consumed IDs return `unknown upload`; abort does not delete a
committed object.

| Param       | Type   | Required | Notes                                                           |
| ----------- | ------ | -------- | --------------------------------------------------------------- |
| `upload_id` | string | yes      | 32-character lowercase-hex capability returned by `blob.begin`. |

```
request(ops="blob.put(bytes=\"aGVsbG8=\")")
request(ops="blob.stat(content_ref=\"<64-char-hex>\")")
request(ops="blob.begin(size=5)")
request(ops="blob.put_part(upload_id=\"<32-char-hex>\", index=0, bytes=\"aGVsbG8=\")")
request(ops="blob.commit(upload_id=\"<32-char-hex>\")")
```

---

## Further reading

- [Getting Started](getting-started.html): install and connect an MCP client.
- [Knowledge Graph Modeling](knowledge-graph.html): entity kinds, edge relations, patterns.
- [Memory and Recall](memory.html): salience, decay, and recall internals.
- [Search and Retrieval](search.html): FTS, vector, hybrid fusion, reranking.
- [GTD Task Management](tasks.html): task lifecycle in depth.
- [Prompt Cookbook](prompt-cookbook.html): ready-to-use verb patterns.
- [ADR-016: request DSL](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-016-request-dsl.md)
- [ADR-002: Closed Edge Ontology](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-002-edge-ontology.md)

## `tool` pack — 19 verbs

Registry objects are `project` entities typed `tool`, `skill`, `plugin` or `verb`, tagged
`tool-registry`; capabilities are `concept` entities typed `capability` joined by `implements` edges
(ADR-180). Every decision answer carries `decision` (`allow`, `deny`, `ask`), `source` (`grant`,
`policy`, `default`) and the row id it came from.

### `tool.register` — Commissive

`tool.register(name, kind="tool", description, schema, source, side_effect="write", trust="external", network, executable_digest, capabilities=[], tags=[], body, body_ref, media_type)`.
Creates the object or returns the existing one by name (`created: false`); capabilities are created when
absent and linked.

`body` supplies text; `body_ref` names an existing blob. Supply at most one, with optional
`media_type` (default `text/plain`). The body is stored as a role-keyed rendition of the registry
row. Registering a changed body replaces that rendition and records the new content digest;
omitting it preserves the existing rendition. Body publication requires the tool registry on the
main backend and a configured blob store. The row and its body are written separately; a failed
body publication can leave the row without the requested body.

`network="outbound"` declares that runs of an `exec:` registration need outbound network, and requires
`executable_digest`, the BLAKE3 digest of the registered file as 64 lowercase hexadecimal characters
(ADR-181). Either one alone, any other `network` value, and a declaration on a source that is not `exec:`
are refused naming the reason. Both values join the definition a grant pins, so writing either one onto a
granted row ends that grant. On an existing name a passed declaration must equal the stored one: a different
value, or `network` passed for a row that has none, is refused naming the property and the stored value,
before any update or capability link. A registration that passes neither key returns the row as stored.

### `tool.ingest` — Commissive

`tool.ingest(source="khive")` registers every loaded verb under `khive:<pack>` with one capability per
pack; `tool.ingest(source="mcp", server, tools=[...])` registers an MCP `tools/list` payload under
`mcp:<server>`. `tool.ingest(source="skills:<dir>")` reads `SKILL.md` in that directory and its
immediate subdirectories, storing each file as the body. The directory must be under the import root
and server file transfers must be enabled. It accepts at most 1,000 entries and 1 MiB per skill file.
Returns `registered` and `existing` counts.

### `tool.suggest` — Assertive

`tool.suggest(query, limit=10, kind, actor)`: hybrid search over the registry merged with capability
concepts expanded through `implements`; each hit carries `score`, `via` (capability names) and the
caller's `decision`, as well as `has_body` and `body_size`. Body text is not indexed for suggestion.

### `tool.describe` / `tool.list` — Assertive

`tool.describe(tool, actor)` returns the full object with `schema`, `capabilities`, `decision`,
`has_body` and `body_size`;
`tool.list(kind, limit=100, offset=0)` pages the registry. `source` keeps rows whose source equals the value
and `source_prefix` rows whose source starts with it (case-sensitive, for example `mcp:`); the two do not
combine. With `include_decision=true` each row carries `decision` for `actor` (default the caller), as
`tool.describe` reports it, and the response names the `actor`.

### `tool.read` — Assertive

`tool.read(tool, start_line, end_line)` reads the stored body as UTF-8 text after the decision
for the caller as reported by `tool.describe`. Both line bounds are optional, one-based and inclusive. The result
also carries the content reference, media type and size in bytes. A missing body or a decision
other than `allow` is refused.

### `tool.check` — Assertive

`tool.check(tool, actor, args)`: active grant, then the most specific matching policy (`deny` over `ask` over
`allow` on ties), then the default (`allow` for `read` side effects, `ask` otherwise and for unregistered
names). An `allow` from a counted grant also reports `uses_left`; checking consumes no use.

With `args` the decision is for that call (`{}` describes a call with no arguments). A grant on a request
that holds one call's arguments (`tool.request` below) answers only a check whose `args` have the same
digest, taken over the canonical JSON of the value, so key order and whitespace do not change it. Without
`args` no such grant answers.

For a registered tool the side effect is the stricter of the row's and its target's own class: a
`khive:<pack>` verb is `read` only when that pack serves it and the gate classifies it as a read,
an `mcp:<server>` tool only when its mount lists it with effect `read` (a row named
`<server>.<tool>` is looked up as `<tool>`), and a target with no class counts as `write`. The decision's
`side_effect` reports that value; the row keeps what its registrant wrote.

### `tool.call` — Assertive

`tool.call(tool, args={})` runs one registered tool for the caller. It first takes the decision
`tool.check` gives the caller and records it as a `tool_check_decided` event; a `deny` or `ask`
refuses with the decision object and that event's id, and nothing runs. An argument other than
`tool`, `request_id`, `args` and `namespace` is refused before anything is recorded, and so is a `namespace` inside
`args` other than the call's own; no key of `args` changes the actor the target runs as. The decision is
for the call's `args` (absent `args` are `{}`), so a grant on a request that holds one call's arguments
allows only a call whose `args` have the same digest. On `allow`:

- A `khive:<pack>` row runs the verb it names through the verb registry under the caller's identity,
  so the gate checks that verb as it checks a direct call, and in the call's own namespace and read
  set: a call made with `namespace` runs its target there. The reply is that verb's result, unchanged.
  A denial by the gate refuses the call with `permission_denied`.
- An `mcp:<server>` row runs its tool through the mount of that name as the verb `<server>.<tool>`
  (a row named `<server>.<tool>` runs that verb), and the reply is the mounted tool's result. It is
  refused with `mount_not_configured` when no mount has that name, and with `tool_not_in_catalog`,
  naming the mount and the verb, when the mount's pinned catalog does not list the tool; nothing
  reaches the server either way. A mounted call that ends in an error returns the mount's error.
  When the request was sent to the server and the call ended in `tool_timeout`, `transport_closed`,
  `invalid_response` or `response_too_large`, a tool whose side effect is not `read` may have been
  applied: the error's details then carry `outcome: "unknown"` and, when a counted grant allowed
  the call, `grant_id` and `uses_left`, and the call is recorded as `unknown`. A call the mount
  refuses before the send because it cannot confirm the tool against its pinned catalog entry is
  refused with the mount's class and `catalog_drift`, recorded as `refused`, and its error carries
  `receipt_id`. A catalog refresh that fails before that check keeps its own class and reason, and a
  stored catalog the host cannot read ends the call with `catalog_unavailable`. Every
  other end is recorded as `failed`; after the send, `failed` means the server
  answered with an error and says nothing about what it did before answering. `tool.call` never
  retries.
- An `exec:` row is refused with `use_exec_run` (run it with `exec.run`), any other source with
  `source_not_callable`, an unregistered name with `not_registered`, a `khive:<pack>` row whose verb
  that pack does not serve, or no loaded pack serves, or a pack serves only as an internal handler
  that the request surface refuses by name, with `verb_not_served`, and a row named
  `tool.call` with `calls_itself`. A row `stats` with source `khive:memory` is refused even though
  the `kg` pack serves `stats`, since its decision was made for the `memory` pack.
- A counted grant's use is spent before the dispatch and is not returned when the target fails. A
  call that finds the last use already spent by another call is refused with `grant_spent`, naming
  the grant. Under a counted grant, a target that decides its own grant (a `git` verb,
  `tool.correct_source` or `tool.restore`) is refused with `counted_grant_not_admitted` before any
  use is spent: call such a verb directly. A spend that fails in the store rolls back, dispatches
  nothing, records the call with `spend_failed` and the error's kind, and returns the store's error.

`tool.call(request_id)` runs the call a granted request holds (`tool.request` with `args`) and takes
no `tool` or `args`; a call that gives both forms, or neither, is refused before anything is recorded.
The stored arguments run at most once. One transaction marks the request's call as run, naming the
receipt, and spends one use of its grant; when that transaction fails nothing runs, both stay as they
were, and the call is recorded with `consume_failed`. A request that holds no call is refused with
`no_stored_call`, one whose call already ran with `call_already_run`, naming that run's receipt, and
one whose grant does not allow the caller now (it is not granted, or it was revoked, expired, spent or
made for another actor, or the tool's registration changed since) with `grant_not_live`. The row's
source is checked as for the first form. A request id that names no request is refused as not found
and recorded nowhere; every other refusal is recorded. A resume consults no policy, so a `deny`
written after the grant stops it only once the grant is revoked. A call stopped after that
transaction and before its dispatch stays marked as run and is not run again.

Every call allowed at its decision appends one `tool_called` event without the arguments or the
result: the actor, the row, the verb dispatched, the digest of the arguments dispatched, the
decision's source and id, `uses_left`, the outcome, and an error class and reason from the fixed list in ADR-180 Amendment 9 item 9. A refusal
after the decision names that event's id as `receipt_id`. The event of a call run by
`tool.call(request_id)` also carries `request_id` and `resumed: true`.

In a `request` response, the call's entry carries that event beside `result` as
`receipt: {"kind": "tool_called", "id": "<event id>"}`, and `get(id=<event id>)` reads it back.
`result` stays the target's result, so `|` and `$prev` chain as before and `$prev` never resolves to
the receipt. When the event cannot be written after the target ran, the entry carries
`receipt: null` and a `tool_called_record_failed` advisory whose `decision_event_id` names the
decision event that records the allow. A caller that dispatches through the verb registry directly
gets the result and no `receipt`.

### `tool.request` — Directive

`tool.request(tool, actor, args, scope, reason, notify)`: returns the decision with `request_id: null` when
already allowed; otherwise inserts a `requested` row and, when `notify` names an actor and the comm pack
is loaded, mails it.

With `args` the request holds that one call: a row is recorded even when policy already allows, its
`args_digest` and `args` are listed by `tool.requests` and never change, and a grant on it allows only a
call whose arguments have the same digest. `args` are refused for a tool `tool.call` does not run (a row
whose source is not `khive:` or `mcp:`), above 65536 canonical bytes, when a `namespace` inside them
names another namespace, or when the credential screen flags a value; the refusal names the value's
path, never the value. `tool.call(request_id)` runs the held call once the request is granted.

### `tool.grant` / `tool.deny` / `tool.revoke` — Declaration

`tool.grant(id, expires_in_s, uses, note)` from `requested` or `denied`; `tool.deny(id, note)` from
`requested` or `granted`; `tool.revoke(id, note)` from `granted`. Any other transition is refused with the
current status. A requester cannot grant its own request.

`uses` is optional and must be a positive integer. It is stored on the grant as `uses_left`, and a
counted grant is active only while `uses_left` is above zero. The grant decision sets the count: a
grant without `uses` is uncounted, whatever count the request held before, except on a request that
holds one call's `args`, where it allows one use. `tool.call` allowed by a
counted grant spends one use before its dispatch. `exec.run` allowed by a counted grant
spends one use after its pre-launch checks pass and before the sandbox starts; a run refused by
those checks spends none. A spent use is not returned, whether the run then fails before its
process starts (materializing its tree, preparing its sandbox directory or profile, spawning) or
after it starts. When the grant is no
longer active by then (its last use was spent, or it was revoked or expired after the decision), the
run is refused with `grant_spent`, naming the grant, and is not decided again. A spent grant keeps
status `granted` with `uses_left` 0. `tool.deny` and `tool.revoke` keep the count.
`tool.correct_source` admitted by a counted grant spends one use in the transaction that changes the
source, so the use and the change commit together. A correction refused before that transaction, or
one that returns `unchanged: true`, spends none; a grant that is no longer active inside it refuses
the correction with `grant_spent` and changes nothing. A counted grant does not admit `tool.restore`
or any `git` verb, none of which spends a use: such a git call is refused as `policy_denied`, and its receipt's policy reads `deny` from `counted_grant`, naming
the grant. A decision consults an active grant before any policy row, so this holds where a policy
row allows the verb too; revoking the counted grant leaves the policy row to decide.

Approval of a registered name stores `registry_id` and `definition_digest`, pinning
the current `source`, `side_effect`, `trust`, and `schema`. An active grant must
match both the current registry object and those policy inputs; a stale or partial
pin falls through to policy/default without changing the row's `granted` status.
Description and capabilities are outside the pin. Requests themselves are unpinned.

An unregistered-name grant has null pins. First matching registration records
`invalidated_by_registry_id` and `invalidated_at` on that grant; deleting the
registration does not reactivate it. This also covers existing matching wildcard
registrations when an unpinned approval is made. Deny/revoke retain those markers;
only an explicit approval bound to a live registry object clears them. Schema
upgrades preserve legacy decisions and may add invalidation evidence, never
unapproved pins; deleted registration history unavailable at upgrade cannot be
reconstructed.

### `tool.requests` / `tool.policy` / `tool.policies`

`tool.requests(status, actor, tool, limit=50)` lists grant rows; `tool.policy(actor, tool, decision, note)`
stores a rule where `actor` and `tool` are exact labels, trailing-`*` prefixes or `*`;
`tool.policies(actor, limit=100)` lists rules. `after` walks every rule in pages: pass `""` to start
and each page's `next_after` to continue, with the same `actor`; the last page returns
`next_after: null`. Rows come newest first, ties broken by id, so a walk visits each row once.
`after` and `policy_id` are exclusive.

### `tool.policy_delete` — Commissive

`tool.policy_delete(actor, tool, namespace)` retires the live policy whose stored `actor` and `tool`
labels exactly match the supplied strings, in the request's namespace. `actor` and `tool` are required
nonempty strings; `namespace` is the optional shared request override. A stored pattern such as
`actor="svc:*"` is matched literally when retiring it, so this call retires only that named rule.

Returns `{ "ok": true, "policy": {...} }` with the retained policy row, its correction `history`, and
the retirement fields `deleted_at` and `deleted_by`. `tool.policies` continues to expose the retired
row; `tool.check` excludes it while retaining its normal grant, live-policy, then default precedence. If no live
rule has those exact labels, including on a repeated deletion, the call refuses with a not-found
error. See [ADR-180 Amendment 3](../adr/ADR-180-tool-pack.md#amendment-3-2026-09-11-a-policy-is-correctable-and-a-correction-that-changes-nothing-is-refused).

### `tool.correct_source` — Commissive

`tool.correct_source(tool, source, namespace)` changes the `source` of a registration in the request's
namespace in place and keeps its id, name, kind and every other field. Only an active grant on
`tool.correct_source` for the caller admits it; a policy `allow` does not. It refuses any other argument, a
retired row, a row with no stored source, a source whose scheme (the text before the first `:`) differs
from the stored one, and a row that declares `network`, `executable_digest` or `program`. Each of those
is registered under a new name instead. An equal source returns `unchanged: true` and writes nothing.

One transaction writes the new source, retires every live `allow` policy in the namespace whose tool
label contains no `*` and equals the row's name, and appends one `tool_registration_changed` and one
`tool_source_corrected` event. `ask` and `deny` rules stay live, and grants pinned to the old definition
stop matching. The result carries `id`, `full_id`, `updated`, `unchanged`, `source_before`,
`source_after`, `policies_retired` (each rule's `id`, `actor`, `decision` and `scope`; `scope` is `null`
because policies carry none), `grants_inactive` (grants in the namespace still pinned to the old
definition) and `post_commit_degradations`. See [ADR-180 Amendment 13](../adr/ADR-180-tool-pack.md).

### `tool.restore` — Commissive

`tool.restore(tool, namespace)` gives a retired registration in the request's namespace back its
identity: the same id, name, kind, properties, tags and creation time, with `restored_at` recorded.
Only an active grant on `tool.restore` for the caller admits it; a policy `allow` does not. It refuses
any other argument, and refuses while a live registration in the namespace holds the same name. A
live row returns `restored: false` and writes nothing.

One transaction clears the deletion, ends every unpinned grant in the namespace whose tool label
matches the name (exactly, as `*`, or as a prefix pattern), and appends one
`tool_registration_restored` event. Policies and grants retired with the registration stay retired,
and a grant pinned to the row that was decided before the restore no longer matches, so use is asked
for again. The result carries `id`, `full_id`, `restored`, `policies_not_reinstated` (each rule's
`id`, `actor`, `decision` and `scope`), `grants_not_reinstated` and `grants_invalidated` (each grant's
`id` and `actor`), `policies_in_force` (live rules naming the tool) and `post_commit_degradations`.
See [ADR-180 Amendment 13](../adr/ADR-180-tool-pack.md).
