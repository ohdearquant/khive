# kkernel Operator Guide

This guide is for the human or agent **operating** a khive deployment: running migrations,
moving data between databases, reindexing embeddings, and diagnosing drift. It is not typical
workflow tooling: day-to-day agents talk to khive through the MCP `request` surface (see the
[README](../README.md#the-mcp-verb-surface) and [AGENTS.md](../AGENTS.md)), never through this
CLI. `kkernel` is the admin binary underneath that surface (`kkernel mcp` serves `request`), plus
a set of subcommands for the operations that don't belong on the agent-facing wire.

Every claim in this document was checked against the source in `crates/kkernel/src/`; file
references are given per section so behavior can be re-verified after a change. Where the code's
actual behavior differs from what `--help` or a doc comment implies, this guide says so
explicitly and describes what the code does.

---

## 1. What kkernel is, and how to navigate it

`kkernel` is one binary with a clap subcommand tree (`crates/kkernel/src/main.rs:34-88`):

| Subcommand                           | Mutates data?                              | Purpose                                                                                 |
| ------------------------------------ | ------------------------------------------ | --------------------------------------------------------------------------------------- |
| `sync`                               | yes (target DB)                            | Rebuild a SQLite DB from `.khive/kg/{entities,edges}.ndjson`                            |
| `pack list` / `pack handler <name>`  | no                                         | Introspect registered packs (verbs, note/entity kinds)                                  |
| `kg validate`                        | no (mutates only with `--fix`)             | Structural + rule-based lint of tracked `.khive/kg/*.ndjson`                            |
| `kg init`                            | yes (repo scaffolding)                     | Create `.khive/kg/`, `config.toml`, pre-commit hook, optional CI workflow               |
| `kg hook install\|uninstall\|status` | yes (`.git/hooks/`)                        | Wire/unwire the pre-commit hook                                                         |
| `kg fetch` (alias `kg sync`)         | yes (cache dir)                            | Pull a remote KG archive with SHA-256 pin verification                                  |
| `kg export`                          | no (writes an output file, not the DB)     | Dump a namespace's entities+edges to one JSON archive                                   |
| `kg import`                          | yes (target DB)                            | Load an archive/JSON/NDJSON file into a DB                                              |
| `kg status`                          | no                                         | Compare DB content hash against tracked NDJSON content hash                             |
| `kg commit`                          | yes (a separate local-only git repo)       | Validate + git-commit a staged tier-2 change-set (ADR-102 Amendment to ADR-020)         |
| `db migrate` / `db check`            | `migrate` yes, `check` no                  | Apply or report pending schema migrations                                               |
| `engine list` / `status`             | no                                         | Inspect the `_embedding_models` table                                                   |
| `engine retire`                      | yes (only with `--apply`)                  | Remove the vectors of engines the configuration no longer lists (see §3)                |
| `engine migrate` / `drift-check`     | n/a                                        | **Not implemented**, always return an error (see §3)                                    |
| `vector capabilities`                | no                                         | Print the sqlite-vec backend's static capability set                                    |
| `vector sweep`                       | yes (no vector deletions with `--dry-run`) | Remove orphan vectors from the selected engines' model stores (see §3)                  |
| `reindex`                            | yes (vectors + FTS)                        | Re-embed entities/notes/knowledge, fanning out across configured engines                |
| `exec`                               | depends on the ops given                   | Run a verb DSL expression, or drain due `scheduled_event` notes with `--pending-events` |
| `mcp`                                | yes (serves writes)                        | Serve the MCP `request` surface (stdio/daemon/transport)                                |
| `git-annotation-repair`              | apply yes; preview reads repair state      | Reconcile historical commit-to-project annotations for one project                      |
| `backend list` / `info`              | yes (see caveat below)                     | Enumerate configured backends                                                           |

Read-only vs. mutating is a useful mental split when deciding what's safe to run against a
production database without a backup first: `kg status`, `kg validate` (no `--fix`), `pack list`,
`engine list`/`status`, `vector capabilities`, and `db check` never write. Everything else can.

`backend list` / `backend info` are **not** read-only today, despite only "enumerating" backends
on their surface. The v1 implementation builds a synthetic single-backend registry from
`RuntimeConfig::default()` and constructs a real `KhiveRuntime` over it (`main.rs:532-547`).
`KhiveRuntime::new` creates the parent directory of the default DB path if missing, opens or
creates the SQLite file, and applies ordinary pending migrations. It may complete V21 only for an
empty/fresh attachment state; a legacy V20 database requiring authenticated application backfill
fails and must use the async MCP/kkernel host coordinator.
So `kkernel backend list` (and `info`) can create/open/migrate the default runtime database
(`~/.khive/khive.db`) today, on a machine where that file is absent or stale, purely as a side
effect of listing backends.

### Shared conventions

- **Output**: most reporting commands print one line of JSON to stdout by default (most also
  accept `--human` for a readable table/summary instead). This is not universal: `kg validate`
  defaults to text output, not JSON (`OutputFormat::Text` is the `--format` default,
  `kg/types.rs:55-57`, `kg/validate.rs:134-140`); `kg init` and `kg hook install`/`uninstall`
  print human status lines, not JSON (`kg/init.rs:112-130`, `kg/init.rs:191-195`); `kg export`
  writes an archive file rather than emitting a JSON summary line; and the pending-events drain
  prints its summary as pretty-printed (multi-line) JSON, not a single line
  (`pending_events.rs:731-745`). Logs (tracing) always go to stderr, so piping stdout never mixes
  log noise into the JSON (`kkernel/src/cli.rs:init_tracing`). Stderr logging is best-effort: a
  failed or closed stderr consumer does not terminate the stdin/stdout MCP serving loop.
- **Log level**: `--log <level>` or `KHIVE_LOG` (global arg, default `warn`,
  `main.rs:41-43`). The `lattice_inference` tokenizer-size warning is filtered to `error`
  regardless of the requested level (`main.rs:456`).
- **`--db` / `KHIVE_DB` resolution**: shared across `reindex`, `exec`, and the pending-events
  drain via `crate::dbpath::resolve_db_override` (`dbpath.rs:13-19`). `:memory:` is a sentinel for
  the ephemeral in-memory database (`db_path: None`), not a file literally named `:memory:`:
  SQLite would otherwise treat that string as a real (per-connection, effectively empty-schema)
  file. Omitting `--db` leaves `RuntimeConfig::default().db_path` in place, which resolves to
  `~/.khive/khive.db`. Several `kg` subcommands (`export`, `import`, `status`) instead require
  `--db` explicitly with **no default**, specifically so an operator command never silently
  targets `~/.khive/khive.db` (`kg/types.rs:147, 162`, comment: "so this command never defaults to
  `~/.khive`").
- **Config / namespace resolution parity with `kkernel mcp`**: `reindex` calls the exact same
  `khive_mcp::serve::resolve_runtime_config` function that `kkernel mcp` uses to build its
  `RuntimeConfig` (`reindex.rs:498-525`, `khive-mcp/src/serve/runtime_config.rs`, the doc comment on
  that function states it was "extracted from `build_server` so `kkernel reindex` reuses the exact
  engine and db resolution, otherwise an admin reindex writes vectors for the default/env model
  set while the MCP server serves recall from the config-file `[[engines]]` set"). The precedence
  is: explicit `--namespace`/`KHIVE_NAMESPACE` (skips the config tier entirely) → `[actor] id` in
  the resolved `khive.toml` → default `"local"`. `exec` and the pending-events drain resolve
  namespace independently (a plain `Namespace::parse(&args.namespace)`, default `"local"`, no
  config-file `[actor] id` tier), so `exec`/`--pending-events` do not pick up `[actor] id` the way
  `reindex`/`mcp` do. `kg export`/`import`/`status`/`fetch` take `--namespace` directly with no
  config-file fallback at all.
- **`~/.khive/.env`**: loaded once at process start via `dotenvy` before argument parsing
  (`load_khive_dotenv` in `crates/kkernel/src/cli.rs`). Real environment variables always win over
  the file; a missing file is not an error. The file is not loaded at all when `KHIVE_ACTOR` or
  `KHIVE_NAMESPACE` in the process environment, or any `--actor` or `--namespace` argument
  (including one after `--`, such as the daemon arguments of `kkernel supervisor launch`, so the
  supervisor never holds the values its daemon would inherit), names an `agent:` actor (any case, leading whitespace ignored), or when `KHIVE_LOAD_DOTENV` is `0`,
  `false`, `no`, `off` or an unrecognized value (an empty value counts as unset); when the file
  exists, startup prints one line naming the reason. The check runs before config discovery, so an
  agent identity set only in a config file does not trigger it: such a launch sets
  `KHIVE_LOAD_DOTENV=0`. A daemon that a client starts on demand inherits the client's environment
  but not its arguments, so an agent client that names itself only with `--actor` or `--namespace`
  also sets `KHIVE_LOAD_DOTENV=0`. This keeps the values out of an agent server's environment only:
  a process that can read the file still gets them, so an agent's filesystem sandbox must deny that
  path.

---

## 2. Data import and export

### `kg export` / `kg import`: portable archive files

**Format** (`kg/archive.rs`): a single JSON file, not NDJSON. The envelope (`KgArchive`) carries
`format: "khive-kg"`, `version: "0.1"`, `namespace`, `exported_at`, and `entities`/`edges` arrays:
metadata and data live in one file, unlike `kg fetch`'s cache (which writes a separate `meta.json`
sidecar; see below). Export always includes edges; there is no entities-only mode.

Each entity record carries `keys`, the keys it holds as plain strings under its own kind, and
`aliases`, each with its `origin`; both are omitted when empty (ADR-221 section 4). Import adds them
to an entity that is already stored and removes none. A key that another live entity holds refuses
the import with `import_key_conflict`; under `--on-conflict skip` that entity is skipped instead
and counted in `entities_key_conflict_skipped`.

```bash
kkernel kg export /tmp/my-namespace.khive-kg.json --db ~/.khive/khive.db --namespace my-project
kkernel kg import /tmp/my-namespace.khive-kg.json --db /path/to/target.db --namespace my-project
```

- `kg export <output> --db <path> [--namespace local]`, `output` and `--db` are both required
  (no defaults). Export refuses to run if `--output`, after canonicalizing through symlinks,
  resolves to the same path as `--db`: "would overwrite the database" (`archive.rs:20-38`).
  The write itself is atomic: it creates `<output>.<pid>.inprogress` with `O_EXCL` (refusing to
  follow a pre-existing symlink), `fsync`s it, then renames it into place (`archive.rs:54-80`).
- `kg import <source> --db <path> [--namespace local] [--format archive|json|ndjson|csv|tsv|bibtex] [--verbose]`:
  `source` and `--db` are required. `--format` is inferred from a `.csv`, `.tsv` or `.bib`
  extension and otherwise defaults to `archive`.
  - `--format archive` (default): parses `source` directly as a `KgArchive` JSON envelope and
    completes format/version, entity kind/name, timestamp, and edge-weight validation before the
    target runtime is constructed. Kind validation uses the **full merged pack kind registry**
    (including pack-registered kinds such as `resource`) discovered against an in-memory validation
    runtime, so malformed input cannot create or migrate `--db`.
  - `--format json` / `--format ndjson`: parsed through `khive_vcs_adapters::JsonFormatAdapter`,
    a flat array of entity/edge records in the adapter's own wire shape (a `json` file is one JSON
    array; an `ndjson` file is one record per line, joined into an array before parsing). These
    formats pass the merged pack kind registry into the adapter, so pack-registered kinds such as
    `resource` use the same installed taxonomy as archive import. Canonical `source`+`target`
    identifies an edge; `from`/`to` remain entity metadata; a complete dual entity/edge signature
    is rejected as ambiguous. Required names must be non-blank and present timestamps must be valid
    RFC 3339 strings. Entity labels retain their original nonblank bytes. Edge properties and the
    two timestamps remain top-level portable fields and persist as storage metadata/provenance.
  - `--format bibtex`: streamed through `khive_vcs_adapters::BibtexFormatAdapter`, which maps
    entries to paper entities and resolves crossrefs to edges. A malformed entry is skipped with a
    warning and its neighbours are kept; duplicate keys, unresolved crossrefs, invalid UTF-8, read
    errors and oversized entries abort before `--db` is opened. `--default-kind` is refused. The
    JSON summary adds an `adapter` object with `entries`, `skipped` and `warnings`.
  - A malformed record anywhere in an archive, `json`, or `ndjson` input aborts before the target
    runtime is constructed; `--db` is neither created nor migrated and earlier valid records are
    not partially applied.
  - The positional `source` argument points at an arbitrary file the operator names. It is **not** the same as reading
    the repo's tracked `.khive/kg/{entities,edges}.ndjson`; that directory-reading path
    (`archive_from_ndjson_repo`) is used only by `kg status`, and separately by `kkernel sync` /
    `kg fetch` for the NDJSON-in-a-git-repo workflow. Whether `import_kg` itself is
    upsert/idempotent or replaces existing records is decided inside `khive-runtime`
    (`runtime.import_kg`, not in this crate); this guide does not assert either way; verify
    against `crates/khive-runtime` before relying on repeatable-import behavior.
  - `kg validate`'s rule pipeline is never invoked by export/import; they are a fully separate
    code path from the tracked-NDJSON validate/status pipeline described below.

### `kg fetch` (alias: `kg sync`): pull a remote KG archive

`kg fetch` is a thin CLI-args adapter over the same `run_sync_remote` in `khive-vcs` that performs
SHA-256 pin verification (`kg/fetch.rs:8-32`, `khive-vcs/src/sync.rs`). It clones the remote
sparsely (`--filter=blob:none`, checking out only `entities.ndjson`/`edges.ndjson`), hashes the
result, and, if a pin is supplied, fails closed on a mismatch:

```bash
kkernel kg fetch upstream --url https://github.com/org/kg-data.git --ref main \
  --pin sha256:<64-hex> --namespace shared
```

- `remote` is positional (the cache directory name under `.khive/kg/remotes/<remote>/`), not
  `--remote`.
- `--url` is required; `--ref` defaults to `main`; `--namespace` defaults to `local`.
- `--pin sha256:<hex>` triggers fail-closed comparison against the archive's computed content
  hash; omit it to fetch unconditionally (the hash is still computed and written to `meta.json`
  for later pinning).
- `--repin` accepts the fetched content regardless of the existing pin and returns the new hash so
  the caller can update `schema.yaml`/config with it.
- Output: `.khive/kg/remotes/<remote>/{entities.ndjson, edges.ndjson, meta.json}`, published via a
  staged directory replacement (`khive-vcs/src/sync.rs`, `publish_remote_cache` and
  `atomic_replace_dir`); a crash between the two renames may leave the target briefly absent,
  with the old directory in a `.replaced~*` sibling recovered by the next publish.
  `.khive/.gitignore` excludes the entire `kg/remotes/` tree, including swap backups, even though
  the repository's own KG export is committed. Before writing any cache generation, fetch also
  creates `kg/remotes/.gitignore` with `*`, protecting repositories with the older parent rule.
  Recovery accepts only backups carrying the
  ownership marker written before the swap. A matching
  directory without that marker is left untouched and reported on stderr; inspect it before
  manual recovery. A reader never sees a mix of old and new files within the target.
  `meta.json` records `fetched_at`, the resolved `git_ref`, `commit_sha`, and `content_hash`.
  An older `.replaced-<digits>` sibling is also left untouched because it may be a valid
  remote cache.
  Repositories initialized before this ignore rule should update their tracked `.khive/.gitignore`;
  neither the parent nor the nested ignore rule untracks cache files that were already committed.
- Git remote URLs and any embedded credentials are redacted from error messages before they reach
  stdout/stderr (`khive-vcs/src/sync.rs:462-523`).
- Remote validation uses the same full deterministic gate as local sync. Edge properties are part
  of `content_hash`, so a metadata-only remote change fails an old pin; independent edge creation
  and update timestamps are preserved through archive conversion.

**Do not confuse `kg fetch`/`kg sync` with the top-level `kkernel sync`.** They share a name
fragment but are different commands: `kkernel sync --repo . --db <path> [--namespace local]`
rebuilds a **local** SQLite DB from the repo's own tracked `.khive/kg/*.ndjson` (no remote, no
pin), atomically: it builds the new database in a unique sibling staging directory and renames it
over the target, checkpointing the WAL first so no committed rows are left behind by the rename.
The derived `<db>.ann` directory is moved aside before the rename, put back if the rename fails,
and removed once it succeeds (`run_sync_with_engines` in `khive-vcs/src/sync.rs`). It runs no inference: for the
engines the config selects (`--config`, `KHIVE_CONFIG`, then config discovery anchored at the
`--db` path) it carries an entity's vector from the previous target only when the namespace, model and
prepared-input fingerprint still match the imported entity. The report's `vectors_carried` and
`vectors_missing` count entity and model pairs carried and still due, and `previous_target` says
whether the old target was absent, readable or unavailable (unavailable carries nothing and gives
the reason). `entities_without_vectors` counts the entities vector search cannot find yet, and
stderr names `kkernel reindex --stale-only` for them. `--embed` runs that reindex (entities and notes, no
knowledge pass) on the rebuilt database after the rename and prints its report as a second JSON
line. `kg fetch`/`kg sync` instead
populate a **remote cache directory** with pin verification; it does not touch any SQLite file by
itself. Both validate NDJSON before writing anything (fail-closed): blank names, malformed entity
or edge timestamps, duplicate ids, dangling endpoints, out-of-range edge weights, unsorted files,
and unknown entity kinds/edge relations all abort before publication. Local sync maps edge
`properties` to storage `metadata` and preserves `created_at` and `updated_at` independently.

### `kg status`: drift between DB and tracked NDJSON

```bash
kkernel kg status --repo . --db ~/.khive/khive.db --namespace local
```

Exports the DB's current namespace content, hashes it (`snapshot_id_for_archive`), independently
hashes the repo's tracked `.khive/kg/{entities,edges}.ndjson`, and reports:

```json
{ "db_hash": "sha256:...", "ndjson_hash": "sha256:...", "clean": true }
```

`clean` is a pure content-hash equality check: not a field-by-field diff, so it tells you _that_
the DB and tracked files disagree, not _what_ disagrees (use `kg export` + a diff tool for that).
Edge properties contribute to this hash after recursive key canonicalization; a metadata-only edge
change therefore makes `clean` false.
**`kg status` never calls `std::process::exit`**: a "dirty" result is reported only via
`clean: false` in the JSON, not a nonzero exit code (`kg/status.rs`). This is the opposite of `kg
validate` (below), which does hard-exit on failure. A cron/CI check against drift must parse
`clean` from the JSON, not the process exit code. A repo with no `.khive/kg/` directory at all
does not error here; missing NDJSON files are treated as empty sets.

### `kg validate`: pre-commit gate for tracked NDJSON

```bash
kkernel kg validate --repo . [--strict] [--format text|json|github] [--fix] [--rules path] [--no-rules]
```

Bails immediately (not just a warning) if `.khive/kg/` doesn't exist: "run `kkernel kg init`
first" (`kg/validate.rs:76-81`). Runs seven unconditional built-in structural checks: six at
`error` severity and `sort-order` at `warning` severity. An eighth error-severity check,
`valid-note-kinds`, runs only when `notes.ndjson` exists. `--no-rules` cannot silence any
applicable structural check: `schema-compliance` (every NDJSON line must parse and carry required
fields, malformed lines are reported, not skipped, "so corrupt NDJSON cannot pass `kg validate`
only to fail later in `kkernel sync`/`kg import`"), `no-duplicate-uuids`, `sort-order`,
`referential-integrity` (every edge `source_id`/`target_id` must resolve, note this is the NDJSON
wire field name, distinct from the `source`/`target` Rust struct fields used by the export/import
archive types), `valid-entity-kinds` (against the merged pack taxonomy), `valid-edge-relations`
(against the closed `EdgeRelation` enum, not the pack registry, edge relations are compile-time
closed per ADR-002), and conditional `valid-note-kinds`. `required-input-files` runs first and
fails closed when mandatory `entities.ndjson` or `edges.ndjson` cannot be read. `notes.ndjson` is
optional when absent, but if present it must also be readable UTF-8.

On top of those, an optional `rules.toml` (default `.khive/kg/rules.toml`, override with
`--rules`, skip entirely with `--no-rules`) adds configurable `warning`/`info`/`error` rules;
`.yaml`/`.yml` is explicitly rejected with a "rename to `.toml`" error. Two rule shapes live in
`rules.toml`: the generic ad-hoc `[[rules]]` array (`id`/`severity`/`kind`/`condition`/
`require_field`/`message` — a single-field-equality-and-presence check over `entity` or `edge`
records), and five built-in, individually-configurable rule classes, each its own top-level
section. Every one of these sections is **opt-in**: a section absent from `rules.toml` does not run at
all (an existing `rules.toml` predating these sections is unaffected), and each section accepts
`enabled = true|false` (default `true` once the section is present) alongside `severity =
"error"|"warning"|"info"` (matching the same severity enum the `[[rules]]` array uses — there is
no separate `"warn"`/`"off"` spelling; use `severity` for the warning/error/info choice and
`enabled = false` to turn a class off entirely):

- **`edge_endpoint_types`** (default severity `error`): checks every edge's `(source kind,
  relation, target kind)` triple against the same canonical endpoint contract the `link`/`update`
  verbs enforce — the ADR-002 base allowlist plus every loaded pack's `EDGE_RULES` (ADR-017),
  fetched live from the pack registry on each run, never a hand-copied table. Edges whose
  endpoints don't resolve within the dataset are skipped (that's `dangling-refs`'s job).
- **`edge_direction_conventions`** (default severity `warning`): flags edges that match a
  configured relation's _reversed_ kind pattern but not its forward pattern — a heuristic for
  likely-inverted directional edges, not a hard contract check. Declare one or more
  `[[edge_direction_conventions.relations]]` entries; a relation with no entry is never checked.
- **`dangling_refs`** (default severity `error`): the configurable counterpart to the always-on
  `referential-integrity` structural check above. `kg validate` has no `--db` flag and never opens
  a live graph connection, so every reference is resolved only within the validated NDJSON dataset
  itself; every violation message says so explicitly ("not in dataset ... no live-graph check
  available in this build") rather than silently passing.
- **`naming_conventions`** (default severity `warning`): entity `name` hygiene — non-empty, no
  leading/trailing whitespace, no parenthetical suffix (e.g. `"Foo (2024 paper)"`, a qualifier
  that belongs in `properties`), and a configurable `max_length` (default 200). Per-entity-kind
  overrides live under `[naming_conventions.kinds.<kind>]`.
- **`citation_date_lint`** (default severity `warning`): flags configured `properties` field
  names (default `year`, `date`, `published_at`, `publication_date`) whose value is a year or
  ISO-ish date after validation time — catching forward-dated citation typos (`year = 2124`).
  Recognises a bare 4-digit year and RFC-3339 / `YYYY-MM-DD` strings; anything else is left
  unchecked rather than guessed at.

```toml
# .khive/kg/rules.toml — built-in rule-class sections (all optional; shown here all enabled)

[edge_endpoint_types]
enabled = true
severity = "error"

[edge_direction_conventions]
enabled = true
severity = "warning"

[[edge_direction_conventions.relations]]
relation = "introduced_by"
forward_source_kinds = ["concept", "artifact", "service"]
forward_target_kinds = ["document", "person"]
# Illustrative, not the canonical endpoint allowlist: the runtime's endpoint
# table is authoritative for which pairs a live write accepts.

[dangling_refs]
enabled = true
severity = "error"

[naming_conventions]
enabled = true
severity = "warning"
max_length = 200
no_leading_trailing_whitespace = true
no_parenthetical_suffix = true

[naming_conventions.kinds.concept]
max_length = 120

[citation_date_lint]
enabled = true
severity = "warning"
fields = ["year", "date", "published_at", "publication_date"]
```

- `--strict` makes warnings count toward failure too (`passed = errors==0 && (warnings==0 if
  strict)`).
- `--fix` applies the one fixable rule (sort order) **after** the report is printed, so the
  printed pass/fail reflects pre-fix state, and it refuses to touch a file containing malformed
  JSON rather than guessing at a fix (fail-closed).
- **Exit code**: a failing validation calls `std::process::exit(1)` directly
  (`kg/validate.rs:147-149`); `kg commit` (below) shares this hard-exit-on-failure behavior for its
  own pre-commit report, so between them `kg validate` and `kg commit` are the two `kg`
  subcommands that hard-exit on a failing report rather than only reporting it in JSON.

`kg init`'s generated pre-commit hook (below) runs exactly `kkernel kg validate` with no extra
flags whenever staged files touch `entities.ndjson`/`edges.ndjson`; it is bypassed the normal git
way (`git commit --no-verify`).

### `kg commit`: the tier-2 change-set commit primitive

```bash
kkernel kg commit <changeset.ndjson> --rules <rules.toml> --repo <path> -m "<message>" [--format text|json|github]
```

Restores the `kg commit` verb ADR-020 §5 specified (`export + validate + git add + git commit`)
but never shipped, scoped per [ADR-102](adr/ADR-102-tiered-validate-and-merge.md)'s "Amendment to
ADR-020" to the tier-2 flow that ADR defines: landing an already-staged, already-reviewed
[ADR-101](adr/ADR-101-kg-changeset-model.md) NDJSON-delta change-set into ADR-102's own
**local-only** staged-change-set/snapshot repository (D6) — this is a _different_ repository from
the project-repository-embedded `.khive/kg/` layout every other `kg` verb above operates on.
`--repo` here is that separate repository's root, not a project checkout.

**Flow**:

1. Parse `<changeset.ndjson>` via `khive_changeset::from_ndjson` — a malformed file (bad JSON, an
   unrecognized `schema_version`, an op missing a required field such as a `delete`/`merge`
   preimage) fails loud before any validation or git operation runs.
2. Project the change-set's `create` and `link` ops into synthetic `entities.ndjson` /
   `notes.ndjson` / `edges.ndjson` content and run a **subset** of the same rule pass `kg
   validate` uses against them: a local duplicate-stage-id check, `valid-entity-kinds`,
   `valid-note-kinds`, and (if `--rules` enables them) `edge_endpoint_types`,
   `edge_direction_conventions`, `naming_conventions`, `citation_date_lint`, and any generic
   `[[rules]]` entries. Any `error`-severity finding refuses the commit — the report is printed
   (respecting `--format`) and the process hard-exits `1`, exactly like `kg validate`, before any
   git command runs.
3. On a clean pass: refuses (fail-loud, before any git mutation) if `--repo` has **any** configured
   git remote (`git remote` returns a non-empty list) — ADR-102 D6's local-only constraint,
   enforced in code, not by convention. Otherwise stages the change-set file into the repo (in
   place if it already lives under `--repo`, or copied to
   `<repo>/.khive/kg/changesets/<file-name>` if it was staged elsewhere), `git add`s it, and
   `git commit -F <message-file>` with `-m`'s value as the body plus two trailers: `Change-Set-Producer:
   <envelope.producer>` and `Change-Set-Producer-Batch: <envelope.producer>@<staged_at
   microseconds>us` (ADR-101 D4's "producer-assigned batch identifier" trailer — see the crate note
   below for why it is derived rather than read verbatim from a dedicated field). Prints a JSON
   `CommitReport` (`commit_sha`, `changeset_path`, `ops`, `producer`, `producer_batch`) on success.

**Why `referential-integrity`/`dangling-refs` are excluded from step 2**: a change-set is a
_partial_ view of the graph — most `link` ops target entities or notes created by an earlier,
already-committed change-set, not by this one. Running either of those two rule classes against
this change-set alone would flag the overwhelming majority of ordinary edges as broken, a
false-positive storm rather than a real finding, so they are deferred to stage time (where the
producer/reviewer has, or can obtain, full graph context) instead of re-run here.
`edge_endpoint_types`/`edge_direction_conventions` need no such exclusion: both already skip any
edge whose endpoint fails to resolve within the given NDJSON dataset, so restricting them to this
change-set's own `create` ops degrades gracefully rather than false-flagging.
`referential-integrity` is always-on and unaffected (it never runs over `link` ops here — only
`no-duplicate-uuids`/`valid-entity-kinds`/`valid-note-kinds` are always-on at commit time; see
`run_commit_time_rules`). The `dangling-refs` exclusion is implemented by never invoking the
built-in dangling-ref evaluator in the first place (`validate::configurable_rule_checks_partial_view`)
— **not** by filtering the returned findings by id after the fact. A post-hoc `id ==
"dangling-refs"` filter would also swallow a malformed `[dangling_refs] severity = "..."`
config-validation error (which is always real, partial-view or not) and any generic `[[rules]]`
entry a rules author happens to name `"dangling-refs"`, silently letting error-severity findings
through. Both are checked-in regressions (`kg_commit_refuses_malformed_dangling_refs_severity`,
`kg_commit_refuses_generic_rule_named_dangling_refs` in `kg_commit_tier2.rs`).

**Why `update`/`delete`/`merge` ops are not re-projected**: they patch or remove records that
already exist outside this change-set, so `kg commit` has no fresh kind/name/relation data to
check for them beyond what ADR-102 D2 already routes to tier-2 review by construction (`delete`,
`merge`, and any edge-relation/weight change are _always_ tier-2, so a reviewer has already looked
at them before a change-set reaches this command).

**Batch-identifier trailer, a documented gap**: ADR-101 D4 specifies a commit trailer carrying "a
producer-assigned batch identifier," read from the change-set envelope. The shipped
`khive-changeset::Envelope` (schema version 1) carries `producer`, `producer_model_family`, and
`staged_at`, but no separate batch-identifier field. `kg commit` derives the trailer value as
`<producer>@<staged_at_micros>us` — unique per staged change-set and round-trippable, matching
ADR-101 D4's only stated contract for the field — rather than inventing a new envelope field on a
crate this branch does not modify. A future `khive-changeset` schema revision adding an explicit
batch-id field would let this trailer read it directly instead.

**Topology**: no SQLite handle is opened anywhere in this command. `valid-entity-kinds`/
`valid-note-kinds` build their pack-metadata taxonomy the same way `kg validate` does (`db_path:
None`), and every other check reads only the synthetic NDJSON projection or the change-set file
itself — matching ADR-102 D5's MCP-client-only / no-second-DB-handle constraint on live-graph
access.

**Local-repository leak guard**: this repository's entire purpose is committing exported KG
NDJSON, which trips the machine-wide `check-json-data.sh` pre-commit leak guard
(`core.hooksPath`) by default. `kg commit`'s own `git commit` invocation sets
`KHIVE_ALLOW_DATA=1` — that hook's documented, auditable bypass — rather than `--no-verify`.

### `kg init`: repo scaffolding

```bash
kkernel kg init [--repo .] [--ci] [--add-hooks]
```

Creates `.khive/kg/`, `.khive/kg/hooks/`, empty `entities.ndjson`/`edges.ndjson`, `.khive/.gitignore`,
a default `.khive/config.toml`, and the tracked pre-commit hook script. Re-running is safe and never
clobbers existing content: the config is created atomically and kept when it, or a root `khive.toml`,
already exists; the other artifacts are written only when absent; and only the byte-exact ignore
file written by the old initializer is migrated. A legacy `.khive/khive.toml` makes init fail before
it writes anything. `--ci` additionally
writes `.github/workflows/kg-validate.yml` (also existence-gated). `--add-hooks` short-circuits to
the same logic as `kg hook install` below and skips the rest of scaffolding; use it to (re-)wire
the git hook without touching anything else.

`kg hook install|uninstall|status [--repo .]` manage `.git/hooks/pre-commit` independently of
`kg init`: `install` requires the tracked hook script to already exist (run `kg init` first),
removes any existing hook file/symlink, then on Unix **symlinks**
`.git/hooks/pre-commit → .khive/kg/hooks/pre-commit` (on non-Unix platforms it copies the file
instead; there is no symlink fallback there). `status` reports `{symlink_exists,
symlink_target, target_valid}` as JSON.

### `knowledge.import(...)` for corpus ingest

For ingesting a knowledge corpus (atoms/sections), use `kkernel exec` with the `knowledge.import`
verb; `exec` has no special-casing for any verb name; it forwards the DSL string to whichever
pack owns it, exactly like the MCP `request` tool:

```bash
kkernel exec 'knowledge.import(path="/path/to/atlas-markdown", format="atlas_md")' --db ~/.khive/khive.db
kkernel exec 'stats()' --config /absolute/path/to/config.toml
```

The path must lie under a directory listed in `import_roots` in the config's `[knowledge]` section;
with none listed, the verb refuses every path.

See §3 below for `exec`'s general resolution rules, and the `knowledge` pack's own docs for
`import`'s argument shape; that handler lives outside `kkernel` (in the pack crate), not in this
binary.

---

## 3. Reindex

`kkernel reindex` rebuilds embedding vectors and FTS documents for entities, notes, and (unless
excluded) the knowledge corpus. The graph entity/note pass fans out across every embedding engine
registered in the resolved config; knowledge atoms and sections use the default engine that their
read paths query. The knowledge pass rebuilds `fts_knowledge` and `fts_sections` from their
external content, and requires both FTS5 rank-1 integrity checks to pass before reporting success,
only when `--rebuild-fts` is in effect — see below; both indexes are global, not scoped to
`--namespace`, so this is opt-in rather than an unconditional part of every knowledge pass.
Engine resolution is the same one `kkernel mcp` uses (§1). Full flag reference
(`reindex.rs:137-207`):

| Flag                              | Default                                     | Effect                                                                                  |
| --------------------------------- | ------------------------------------------- | --------------------------------------------------------------------------------------- |
| `--db` / `KHIVE_DB`               | `~/.khive/khive.db`                         | Target database; with `[[backends]]`, required and must match one declared SQLite path  |
| `--config` / `KHIVE_CONFIG`       | home-fallback search                        | TOML config path                                                                        |
| `--namespace` / `KHIVE_NAMESPACE` | `"local"` (or `[actor] id` if not explicit) | Namespace to reindex                                                                    |
| `--model <name>`                  | unset → every registered model              | Restrict the graph (entity/note) pass to one embedding model                            |
| `--batch-size <n>`                | `128`                                       | Clamped at runtime to `[1, 500]`, **silently**, no warning printed on clamp             |
| `--keep-existing`                 | off                                         | See below                                                                               |
| `--stale-only`                    | off                                         | See below                                                                               |
| `--knowledge-only`                | off                                         | Skip the entity/note graph pass entirely; run only the knowledge corpus pass            |
| `--no-knowledge`                  | off                                         | Skip the knowledge corpus pass (atoms + sections) entirely                              |
| `--sections-only`                 | off                                         | Narrowest scope: skip the graph pass AND atom re-embedding, only knowledge sections run |
| `--no-sections`                   | off                                         | Skip knowledge sections, still re-embed atoms                                           |
| `--best-effort`                   | off                                         | See below                                                                               |
| `--rebuild-fts`                   | off                                         | Rebuild + rank-1 integrity-check both global knowledge FTS indexes                      |
| `--human`                         | off                                         | Human-readable summary instead of JSON                                                  |

`--knowledge-only`/`--no-knowledge`, `--sections-only`/`--no-knowledge`, and
`--no-sections`/`--sections-only` are declared as clap `conflicts_with` pairs, so invalid
combinations are rejected at parse time, before any of the scope logic below runs
(`reindex.rs:172-191`).

If the selected config declares `[[backends]]`, reindex refuses to infer a
target from the single-backend default. The operator must pass a persistent
`--db` / `KHIVE_DB` path that matches any declared SQLite backend; this permits
an intentional secondary-backend rebuild while catching an omitted or mistyped
path before the runtime opens it. A backend declared `read_only = true` is
never accepted as a reindex target, since reindex always writes. The database
reindex actually opens is bound to the canonical path and filesystem identity
(device + inode) observed at validation time, and re-checked immediately
before open: a symlink retargeted, or the declared file replaced in place,
after validation is refused rather than silently followed. A parent directory
replaced in the narrow window between that re-check and the underlying SQLite
open call is not caught — no lower-level file-descriptor check is available
through the sqlite binding used here.

**Actual scope derivation** (`reindex.rs:583-586`):

```rust
let do_graph     = !args.knowledge_only && !args.sections_only;
let do_knowledge = !args.no_knowledge;
let do_atoms     = do_knowledge && !args.sections_only;
let do_sections  = do_knowledge && !args.no_sections;
```

So `--sections-only` forces `do_atoms = false` regardless of `--no-sections`'s state; it is the
narrowest possible scope, not just "skip the graph pass."

**`--keep-existing`**: without it (default), every staged record is re-embedded and handed to
`VectorStore::insert_batch`. Each subject's old vector is replaced with the new vector in one
per-record savepoint; there is no committed pre-delete, so a failed embed or insert leaves the
prior vector stale rather than absent. With `--keep-existing`, the batch is narrowed to subjects
**not already present for that specific model + namespace** (`filter_unembedded`). Within that
narrowing, only `StorageError::Unsupported` (a backend that does not implement existence checks)
falls back to the conservative "assume nothing is embedded, re-embed everything" path. Any other
`batch_exists` error skips that model's batch and counts it as a failure; it does not silently
re-embed. In both modes the selected graph pass still backfills FTS. There is no
`--embeds-only` mode.

**`--stale-only`**: each record and model pair is judged by the stored vector's input fingerprint,
the hash of the exact text (after bounding and the passage prefix) the vector was computed from. A
pair whose fingerprint equals the one the record's current text gives is kept, with no embedding
call. A pair with no vector (`missing`), a fingerprint from different text (`changed`), or no
fingerprint at all (`unknown`: a vector written by `create` or `update`, or by a provider that does
not attest its input) is re-embedded and replaced as in the default mode, and carries a
fingerprint afterwards. The report's `stale_selection` gives the four counts. FTS documents are
rebuilt for every record, and the knowledge pass fills missing vectors only, as under
`--keep-existing`. The flag conflicts with `--keep-existing`, `--fts-only` and `--id`. After
`kkernel sync` every entity is `missing`, so this is the incremental fill for a rebuilt database.

The default JSON report includes `truncation_by_model`. Each model entry reports `truncated`
(the number of inputs that were bounded) and `discarded_bytes` (source bytes not sent to that
embedder). These counters come from the embedding result itself; entity, note, atom, and section
source text remains complete in SQL and FTS.

**`--best-effort` vs. the fail-closed default**: `ReindexReport::has_failures()`
(`reindex.rs`) is a single predicate covering eight categories: vector embed/insert
errors, entity FTS failures, note FTS failures, knowledge atom failures, a knowledge pass that
didn't complete, Vamana ANN build/persist failure, and knowledge section failures. Without
`--best-effort`, any of these causes `run_reindex` to `bail!`: "reindex completed with failures;
recall/search state may be stale. Re-run, or pass `--best-effort` to accept a partial rebuild."
With `--best-effort`, the same conditions only print a stderr warning and the process still exits
0 (`reindex.rs:888-905`). **All eight categories are treated uniformly**; there is no failure
class that's exempt from `--best-effort` on one side or immune to it on the other. A failed
completion epoch bump is the eighth category. What
`--best-effort` cannot paper over are structural/setup failures that occur _before_ a report even
exists: a bad `--namespace` value, a config resolution failure, a failed runtime open, a failed
`authorize`, or a failed page-list call abort the whole run via `?` regardless of the flag.

**Engine fan-out**: omitting `--model` reindexes graph entities and notes against
`rt.registered_embedding_model_names()`, whatever engines the resolved runtime config actually
registers, not a hardcoded list. If that list is empty (no embedder configured at all), a warning
prints but FTS backfill for entities and notes still runs. Knowledge atoms and sections use only
the default model because every knowledge-search vector path reads only that model. `--model`
still restricts only the graph pass.

**`--rebuild-fts` scoping** (`reindex.rs:202`, `reindex.rs:820-829`): `fts_knowledge` and
`fts_sections` are global tables, not scoped to `--namespace`, while every reindex run targets one
namespace (an omitted `--namespace` resolves to the configured one), so no run shape implies the
rebuild: it is off unless `--rebuild-fts` is passed. The rebuild goes through the operator entry
point `khive_pack_knowledge::rebuild_knowledge_fts_indexes`, which takes no namespace token; the
namespace-scoped `reindex_knowledge` options do not offer it, so holding a namespace token never
grants a whole-database cost. It runs only after a clean knowledge pass. When it runs, the
report carries a `knowledge_fts_rebuild` object naming both index names, elapsed milliseconds, and
the rank-1 integrity-check outcome; the field is absent when the rebuild did not run.

**When to reindex** (genuine in-code rationale, not doc-comment fluff): after relabeling a
namespace (vector rows would otherwise be stranded under the wrong namespace on next write,
`reindex.rs:288-300`); after adding or removing a graph embedding model in config (so entity/note
vectors match the currently configured engine set, `reindex.rs:543-556`); and to force a stale
Vamana ANN snapshot rebuild, since reindex explicitly invalidates ANN snapshots so the next
warm-load rebuilds against the freshly re-embedded vectors (`reindex.rs:699-703`).

After an entity and note pass, a running process can detect the memory index change during a
subsequent vector recall. The check is best effort and runs at most once every five seconds per
model. A process able to build indexes can rebuild in the background while the existing index
serves; there is no guaranteed completion time. The command reports this on stderr after recording
the completion signal.

### `kkernel engine`: inspection, and retiring dropped engines

`engine list [--human] [--db <path>]` and `engine status <name> [--human] [--db <path>]` are the
only implemented subcommands; both open a **read-only** runtime (`new_readonly`) and never
create a missing `~/.khive/khive.db`. `status`'s notion of "drift"/"migration in progress" is
purely a row-state check: does an `_embedding_models` row for that engine have `status="pending"`
(`engine.rs:164-195`); there is no comparison of actual embedding distributions.

`engine migrate <name> [--to <model> | --resume | --abort]` and `engine drift-check <name>
[--sample <n>]` parse and validate their flags but **always return an error**: "not yet
implemented (... deferred to follow-up #2873)", regardless of which options are passed. Their args
are accepted by clap and even mutually validated (`--to`/`--resume`/`--abort` are pairwise
`conflicts_with`), but the handlers do nothing: no DB mutation, no re-embedding, no drift
computation happens today. Do not script against these as if they perform work.

`engine retire [<name>...] [--apply] [--db <path>] [--config <path>] [--busy-timeout-ms <ms>]
[--human]` removes what an embedding engine left in the store after it was dropped from
`[[engines]]`. With no names it reports every built-in engine the store registers that is still in
service and that the configuration does not list; `--apply` with no names is refused, writes
nothing, and lists those engines, so an apply always names what it removes. A configured name is
read in its canonical spelling, so `Multilingual_E5_Small` in `[[engines]]` keeps
`multilingual-e5-small`. It refuses an engine the configuration still
lists (remove it from `[[engines]]` first) and a registered name that is not a built-in model,
because those vector identities belong to a pack. `--db` and `--config` resolve as they do for
`reindex`.

Without `--apply` it writes nothing. It reports, per engine, the vector table and its row count,
and the vector provenance, ANN write-log and consumer rows a retirement would remove. With
`--apply` it does all of it in one write transaction: it drops the vector table, deletes those
rows, and marks the engine's `_embedding_models` rows `archived`. Write-log and consumer rows under
a model name that an engine still in service also uses are kept and listed as
`shared_model_names`. A request is refused before anything is written when it names an engine
twice, names an unknown or already retired engine, or names an engine whose vector table name an
engine still in service maps to as well.

The vector provenance rows are found through that table's primary key and the write-log rows
through its `embedding_model` index. The two consumer tables are scanned, because their keys lead
with the consumer name; they hold one row per consumer, namespace and model.

The applied report gives the store's page counts before and after and the pages freed. Freed pages
go on SQLite's free list and are reused by later writes; the file itself shrinks only after
`VACUUM`. Files outside the database, such as an ANN snapshot on disk, are not touched.

#### Recovering from a reduced-width index binding refusal

An existing reduced-width vector table needs both the configured width and its active model
identity in the database registry. For example, a previously registered custom provider may have
created `vec_embeddinggemma_2_256` without an active registry entry for `embeddinggemma-2@256`.
Startup preserves the table and returns an error.

Remove the reduced peer from `[[engines]]` to resume serving through the remaining configured
engines. Use `kkernel engine status embeddinggemma-2@256 --db <path>` to inspect the recorded
identity. To recover that peer, restore a verified database backup containing the matching table
and active model entry, or configure the peer in a separate writable database and explicitly
re-embed the records there. Keep the original database for recovery. An index's width alone
cannot identify the model and key version that produced it, so there is no automatic adoption.

### `kkernel vector`: capabilities and orphan cleanup

`vector capabilities [--human] [--engine <name>] [--db <path>]` prints a **static** capability
record matching the sqlite-vec backend's compiled-in `OnceLock` (`supports_filter` /
`supports_quantization` / `supports_update` / `supports_multi_field` all `false`,
`supports_batch_search: true`, `supports_orphan_sweep: true`, `supports_vector_read: true`,
`max_dimensions: 8192`, `index_kinds: ["sqlite_vec"]`). Every capability field is pinned to the backend's
`capabilities()` value by a comparison test. The command does not open the database named by
`--db` or inspect the configured engines; `--engine` only sets the report's `engine_name` label
(default `"default"`). The capability values describe the compiled sqlite-vec backend
(`crates/kkernel/src/vector.rs`).
For a nonempty batch, the SQLite backend runs every query on one admitted reader
and one read snapshot.

`vector sweep [--namespace <ns>...] [--max-delete <n>] [--dry-run] [--engine <name>] [--db <path>]`
removes vector rows whose subject has no live entity, note, or knowledge atom. A soft-deleted
entity, note, or knowledge atom does not protect its vector; live notes include memory records.
The command uses the runtime-configured embedding models, with one sweep per distinct model
store. `--engine` selects an exact `[[engines]].name` from the resolved configuration. When there
are no configured engine entries, the available engine names are the runtime's canonical model
names. Omitting `--engine` sweeps all configured model stores, grouping engine names that share a
model so that each table is swept once.

- Repeat `--namespace` to restrict vector rows to those namespaces. Omitting it sweeps all
  namespaces, independently of the runtime's default namespace.
- `--max-delete` defaults to `1000` and limits deletions across the entire command, shared by all
  selected model stores. Zero deletes no vectors. Values above `4294967295` are rejected before
  the database is opened.
- `--dry-run` counts orphan rows without deleting vectors. It still uses the backend's writer
  transaction. The deletion limit does not cap the rows scanned or the time spent counting.
- `--db` selects the database to maintain.

```bash
kkernel vector sweep --db /path/to/khive.db --dry-run
kkernel vector sweep --db /path/to/khive.db --namespace research --max-delete 100
```

The command prints JSON containing `namespaces` (an empty array means all), `dry_run`,
`max_delete`, aggregate result fields, and a `stores` array. Each store report identifies
`engine_names`, `model`, and `namespaces`, and includes the same result fields:

| Field            | Meaning                                                                              |
| ---------------- | ------------------------------------------------------------------------------------ |
| `scanned`        | Vector rows matching the namespace filter, including live subjects                   |
| `deleted`        | Vectors removed; zero during a dry run                                               |
| `would_delete`   | All orphan vectors found, before applying the deletion limit, including on real runs |
| `max_delete_hit` | Orphans exceeded the available deletion budget                                       |

Store reports use the remaining shared budget at that store; aggregate counts cover all selected
stores. A dry run accounts for the same shared budget while leaving `deleted` at zero
(`crates/kkernel/src/vector.rs`, `crates/khive-db/src/stores/vectors.rs`).

---

## 4. Maintenance

### Historical commit annotation repair (#3532)

Use the selected project's canonical local Git source and a frozen full
commit OID. Run preview first; save its JSON, including `preview_id`, counts,
and `complete_coverage`. Apply only that ID to the same project, source,
namespace, database, and tip:

```bash
kkernel git-annotation-repair --db /path/to/khive.db --namespace local \
  --repo /absolute/repo --project <full-project-uuid> --frozen-tip <full-commit-oid>
kkernel git-annotation-repair --db /path/to/khive.db --namespace local \
  --repo /absolute/repo --project <full-project-uuid> --frozen-tip <full-commit-oid> \
  --apply-preview <preview-id>
```

The preview is a read-only repair pass after ordinary runtime startup, which
can apply pending schema migrations. `complete_coverage=false` means the
checkpoint cannot prove the entire acknowledged history; a non-null
`base_cursor`, unavailable or diverged Git objects, an inconsistent sidecar,
or a changed cursor row is a stop condition. The command also refuses apply
when the preview is stale or an acknowledged SHA has a missing, deleted, or
ambiguous commit note. Tombstoned annotation edges are intentional exclusions,
not links to recreate.

Apply reports `apply.created`, race/skipped counts, failures, and
`after_apply` counts. It leaves both commit cursor rows unchanged and checks
them in each link's write transaction. Success requires complete post-apply
coverage and zero missing links. If a link fails after earlier inserts, save
the partial-write count, fix the cause, then take a new preview and apply its
new ID. The insert is create-only, so this rerun does not duplicate edges or
overwrite curated weights and metadata. See the
[accepted ADR-088 Amendment 1 historical shared-commit rider](adr/ADR-088-amendment-1-git-digest.md#adr-088-amendment-1-rider--historical-shared-commit-project-annotations-3532)
and `crates/khive-pack-git/src/reconcile.rs` for the exact coverage checks.

### Blob-GC attachment rollout: Phase4a before Phase4b

Phase4a is a compatibility release, not the attachment migration. It leaves the database at V20:
it does not create `attachments`, register or run V21, backfill records, change pack/runtime
readers or writers, or drop `entities.content_ref`. Its filesystem
`transactional_orphan_sweep` intentionally returns typed `Unsupported` for both report-only and
destructive calls on V20, pending/incomplete V21, missing required objects, retained legacy
objects, or a schema newer than the exact V21 contract. Malformed schema/evidence or nonfunctional
named fences also fail closed, using the applicable validation, storage, or typed `Unsupported`
error before claim cleanup or deletion. There is no bypass through caller-snapshot `orphan_sweep`:
that API is disabled outright in this release (typed `Unsupported` for every call, both `dry_run`
modes) because it has no way to prove a completed V21 epoch and cannot account for the moodboard
FANN object missing from V20 SQL liveness.

Use this two-release rollout order:

1. Back up the canonical main database and inventory every process that can open it or the shared
   blob root, including daemons, one-shot admin jobs, and independently supervised replicas.
2. Drain every pre-Phase4a process. Install a restart fence (deployment revision pin, disabled old
   unit, or equivalent) so an older binary cannot return and run V20 transactional GC.
3. Deploy Phase4a everywhere while the database remains V20. A typed V20 GC refusal in either mode
   is the expected safe state. Phase4a `db migrate` still knows only the V20 prefix and does not
   perform the attachment cutover.
4. Before introducing Phase4b, quiesce every Phase4a application reader and writer. Only the
   Phase4a GC implementation can interpret an exact completed V21 attachment epoch; its serving,
   pack, runtime, and ordinary migration paths remain V20 consumers. Do not perform a rolling
   Phase4a/Phase4b serving cutover against one database.
5. Run the Phase4b boot-gated migration only with Phase4b tooling, keep serving closed until its
   durable marker is complete, and then admit only Phase4b-or-newer application processes.

The positive completed-V21 Phase4a GC regression exists to prove the compatibility fence itself;
it is not an operator command or authorization to keep Phase4a application traffic live during
cutover. Steps 4-5 are the supported Phase4b cutover path — do not skip the quiescence step or run
a rolling Phase4a/Phase4b serving mix against one database.

### `db migrate` / `db check`

```bash
kkernel db migrate [--config <path>] [--db <path>] [--backend <name>] [--dry-run] [--check] [--human]
kkernel db check   [--config <path>] [--db <path>] [--backend <name>] [--strict] [--human]
```

Both commands load an explicit `--config`/`KHIVE_CONFIG` or use normal config
discovery. With declared `[[backends]]`, omission of `--backend` targets the
configured topology and `--backend <name>` selects a declared backend. Migration
deduplicates physical aliases, inventories and advances every distinct secondary
before canonical `main`, then conditionally resolves bounded hydration when
legacy V20 moodboard evidence must be authenticated and finalizes the resumable
V21 attachment/GC cutover. Exact-current paths and migrations without legacy
moodboard model evidence do not resolve a BlobStore. Selecting a non-main
secondary advances only that empty-authority target; selecting `main` (or a
physical alias of it) retains all secondary prerequisites. With no declared
topology, `--db <path>`/`KHIVE_DB` or the default `~/.khive/khive.db` supplies
the implicit `main`. A concrete DB override must agree with configured `main`
rather than silently replacing the topology.

The admin coordinator is core-only: it does not register packs, instantiate
embedding models, or apply pack-auxiliary DDL. Blob configuration remains active
because bounded hydration may be required to authenticate legacy V20 pack-owned
evidence.

`--dry-run`/`--check` on
`migrate` redirect to `db check` instead of touching anything. `db check` is deliberately
read-only: it inspects `_schema_migrations`' `MAX(version)` directly rather than opening a runtime
(which would migrate-on-open and mask the very state the command exists to report). A missing
database file is reported as version 0 without being created.
It reuses the migration target planner: checking `main` or a SQLite alias of
`main` includes every configured secondary prerequisite, while checking an
independent secondary includes only that target.
Before either command opens a database, the planner validates the complete
configured alias set and rejects physical SQLite aliases whose `read_only` modes
disagree; a named selector cannot bypass that check. With `--db :memory:`, each
configured backend name becomes a distinct ephemeral database, so only the
literal name `main` carries main's prerequisite plan. Migration result rows mark
`prerequisite` by physical backend identity: aliases of the selected main are
targets, while physically distinct secondaries are prerequisites.

`--strict` turns behind, ahead-of-build, or an invalid exact-current schema
(including an inconsistent V21 marker/fence state) into a nonzero exit via
`anyhow::bail!`.

#### V21 two-release rollout (mandatory)

V21 is a destructive, forward-only schema cutover. It must use two releases;
shipping the GC gate and column drop as one fleet rollout is unsafe.

1. Deploy the **Phase 4a GC compatibility epoch gate** to every process that can
   share the database/blob root or invoke transactional blob GC. Phase 4a leaves
   V20 schema and data untouched: it does not create attachments, backfill,
   dual-read or dual-write, or record V21. Its transactional filesystem sweep
   accepts only an exact completed V21 epoch; V20, pending, incomplete, and
   malformed epochs refuse both dry-run and destructive sweep before filesystem
   or claim mutation.
2. Prove fleet convergence on the Phase-4a-or-newer binary, then drain every
   pre-Phase-4a daemon, worker, admin process, and scheduled job that can touch
   the same database or blob root. Prevent the supervisor from restarting an old
   build. Treat this as a deployment gate, not an elapsed-time wait.
3. Quiesce every Phase-4a application-serving/read-write process, or prove that
   it cannot touch the database during cutover. Phase 4a does not make V20 entity
   readers or writers compatible with the V21 column drop. A Phase-4a GC-only
   worker may safely recognize an exact completed V21, but that narrow property
   is not permission to keep a Phase-4a serving process online.
4. Take a matched database/blob-root backup and inventory the topology with
   `kkernel db check --config <path> --human`. Do not substitute the
   caller-snapshot `orphan_sweep` or unconditional `delete` while transactional
   GC is refusing V20; plan blob capacity for this intentional GC pause.
5. Only after the convergence, drain, and service-quiescence evidence is
   recorded, run the Phase-4b migration with
   `kkernel db migrate --config <path>`. The coordinator checks distinct
   secondaries first; any recoverable attachment authority there blocks main.
   Main then stages/backfills, verifies pack-owned evidence, swaps liveness and
   claim fences, drops `entities.content_ref`, and records V21 atomically at
   finalization. A normal Phase-4b host boot can start the same migration, so
   keep the serving fleet stopped and use the controlled admin path for cutover.
6. Run `kkernel db check --config <path> --strict --human` and require every
   planned target to report the exact current schema before starting the
   Phase-4b serving fleet. A pending, incomplete, or malformed marker remains
   fail-closed for serving and GC; curate the reported evidence and rerun the
   coordinator rather than bypassing it.

There is no down migration. Rollback after Phase 4b means stopping the new fleet,
restoring the matched V20 database/blob snapshot, and returning to the Phase-4a
compatibility build. Do not resume its application-serving/read-write processes
until the V20 restore is complete; never point a pre-Phase-4a process at the
cut-over database.

### `db move-namespace`

```bash
kkernel db move-namespace --source <namespace> --route <class>=<target> [--route ...] \
  [--config <path>] [--db <path>] [--backend <name>] [--human]
```

Moves records out of one namespace by a route map (ADR-189). A class is `note:<kind>`,
`entity:<kind>`, `edge`, `edge:<relation>`, `atom` or `domain`; a route for `edge:<relation>`
takes precedence over `edge` for that relation. Every class with rows in the source namespace
needs a route: a class with rows and no route is refused by name, and a class routed with no rows
moves nothing and reports zero. A note that belongs to a stream, or a row that would take an
identity already held in the target namespace, also refuses the move before anything is written.
The move also refuses before writing when operation or charter rows remain in the source,
naming the pack, table and row count. Earlier builds could leave those rows behind.

The command addresses backends as `db check` does: the configured topology, the one `--backend`
names, or the implicit `main` at `--db`. It applies the same map to each backend in turn, inside
one transaction per backend, so each backend moves whole or not at all. SQLite has no transaction
across files, so the command stops at the first backend that refuses or fails, reports the
backends after it as `not_run`, and exits nonzero. Running the same command again resumes: a
backend already moved has nothing left in the source and reports zero.

Each backend must already be at this build's current schema. The command checks it on the
connection that writes, inside the move's transaction, and never creates or migrates a file
(`db migrate` does). The JSON report gives each backend a `status` (`moved`, `refused`, `failed`
or `not_run`). A moved backend lists the subjects moved per route, the rows written per table,
the rows left in the source per table, and the live tool policies and in-force grants left in
the source: authorization state never moves. A refused backend carries `refusal` (for example
`unrouted_class`, `stream_members` or `collisions`) and the error text naming the rows. No verb,
server or daemon request reaches this command.

### `exec --save-file` / `exec --ops-file`: daemon coexistence

When they execute operations, both file-oriented `exec` modes deliberately build a local runtime
instead of forwarding through the warm daemon (ordinary `--ops-file --dry-run` stops before
runtime construction; atomic dry-run builds only the metadata preflight registry and never opens
the target runtime). `--save-file` needs a trusted local result sink; `--ops-file` needs bulk execution,
including optional whole-file atomic behavior, that the daemon protocol does not expose. If a live
daemon has the same database open, the command and daemon are independent SQLite clients.
An atomic dry-run applies the same op-count, topology, and verb-admissibility preflight as a real
atomic run, then prints a summary with `"atomic": true` without opening the target database.
`KHIVE_WRITE_QUEUE=1` does not combine them into one writer because that queue is process-local.

SQLite serializes their writes through the WAL write lock. Each process waits for
`KHIVE_BUSY_TIMEOUT_SECS` (30 seconds by default) and then reports `database is locked` if the
other writer still owns the lock. The CLI does not retry automatically. Configure the environment
for the daemon and the CLI separately if changing the timeout; setting it for one process does not
change the other.

For non-atomic `--ops-file`, a busy op can fail after earlier ops committed. Inspect the printed
failure list and use `--strict` when any failed op must produce a non-zero exit. For
`--ops-file --atomic`, the whole commit pass holds one bounded write transaction; run large units
against an idle daemon or in a maintenance window. A plan-level rollback prints
`atomic.committed=false` and exits non-zero with or without `--strict`. Inspect the envelope to
distinguish a rollback from a post-commit publication error. Admissibility, prepare, and atomic-unit seam errors instead exit
non-zero before printing an atomic result envelope. A deferred reindex or result-rendering failure
after commit is different: it exits zero with `atomic.committed=true`,
`atomic.status="committed_degraded"`, and `atomic.retryable=false`; repair or re-read as directed by
the typed `atomic.degradations` stage, and do not replay the durable mutation. With atomic
`--save-file`, a successful manifest preserves that entire `atomic` block. A sink write, flush, or
rename failure after commit prints the full envelope with
`atomic.degradations[].stage="save_file_publish"` and `atomic.retryable=false`, then exits non-zero;
the exit reports file-publication failure, while `atomic.committed=true` remains authoritative and
forbids replay. For combined non-atomic
`--ops-file --save-file`, file publication is atomic but database chunks commit incrementally.
Every exit after dispatch prints a reconciliation manifest: success uses the ordinary shape; a
failure before the manifest is finalized uses `status="aborted"`, lists confirmed
`committed_chunks`, and identifies any unverified `dispatched_chunk` that may still have database
effects. Its `summary` covers confirmed rows and `unconfirmed_ops` accounts for the remainder. An
abort discards the incomplete temp file and leaves any prior destination unchanged. A `--strict`
failure or an all-failed file exits non-zero after the ordinary manifest has been published, and
keeps that manifest; those paths have a known outcome for every op, so inspect the printed manifest
rather than expecting an aborted one. For successful `--save-file`, the manifest `summary`
carries failure counts and the saved JSONL rows carry per-op error details. Retry only after
checking the manifest and the result file when one was published, and only when the operations are
known to be idempotent.
The normative rationale and mode-by-mode exit contract are in
[the kkernel design note](../crates/kkernel/docs/design.md#exec-daemon-bypass-second-writer-contract-548-adr-067-adr-099).

### `exec --pending-events`: cron drain for scheduled events

```bash
kkernel exec --pending-events --db ~/.khive/khive.db --namespace local --verbose
```

`--pending-events` is mutually exclusive with both the positional `ops` string and `--ops-file`
(clap `conflicts_with`, `exec.rs`) and, when set, bypasses result-presentation and sink handling
(no `--presentation`/`--output-format`/`--save-file` handling). It still honors `--db` and the
explicit `--config` / `KHIVE_CONFIG` tier, then calls
`pending_events::run_pending_events_with_config` directly.

"Pending events" are **notes of kind `scheduled_event`** (the same `notes` substrate as everything
else, created by the `schedule` pack's `remind`/`schedule` verbs), each carrying `trigger_at`,
`status` (`pending`/`firing`/`fired`/`failed`/`missed`/`cancelled`), `event_type` (`remind` default, or `schedule`),
and, for `schedule`-type events, a `payload` DSL action string. Despite taking a `--namespace`
flag, the scan itself is **global across all namespaces**; the flag only sets the drain's home
namespace for authorization; `discover_pending_namespaces` finds every namespace with due events
first.

For `event_type="remind"`, the drain delivers through `comm.send` to the immutable
creator-provenance actor (with the documented legacy fallback). For `event_type="schedule"`, the
stored `payload` DSL is re-parsed and dispatched through the live registry with the event namespace
and provenance-verified actor. Mutable note metadata never grants replay authority.

Delivery is claim- and receipt-based. The pending CAS durably records deterministic occurrence
identity, a fresh invocation id, and a renewable lease before the action begins. The lease defaults
to 300 seconds (`KHIVE_SCHEDULE_LEASE_SECS`) and renews through durable outcome persistence. Outcome and
lifecycle finalization are separate claim-bound writes: an expired durable success resumes
finalization without reinvocation; an expired `invoking` receipt becomes indeterminate and is not
automatically replayed. A known failed one-shot returns to `pending`; a failed named repeat advances
to its next occurrence. A structured ambiguous action result such as `side_effects_unknown` is
terminally indeterminate rather than retryable, and its receipt retains the original
`error_payload` (including `details.outbound_id` when supplied) for reconciliation. A claim that
expires before invocation is recorded `not_invoked`, returned to `pending`, and is not counted as
an action failure. Recovery isolates each expired-row write failure so one poisoned row is counted
and logged without blocking later rows or newly due work. Legacy pre-receipt claims retain the
historical five-minute reclaim path.
Repeat creation accepts `daily`/`weekly`/`monthly`, `every:<N><s|m|h|d>` intervals, and five-field
cron in UTC, the forms the executor advances; anything else is rejected at creation.

There is no `--limit`/batch-size flag for the drain (pagination is a hardcoded internal constant)
and no dry-run mode. **Exit code caveat**: per-event failures accumulate into the printed JSON
summary's `failed` count but do not cause a nonzero process exit; `run_pending_events` only
returns `Err` for structural failures (bad namespace, runtime-open failure). A cron wrapper that
wants to alert on drain failures must parse `failed` out of the JSON summary
(`{scanned, invoked, outcomes_persisted, finalized, fired, advanced, failed, retry_pending,
indeterminate, skipped_not_due, skipped_race, reclaimed, missed_count, missed_ids}`), not rely on the
exit code.

### `pack list` / `pack handler <name>`

```bash
kkernel pack list [--human]
kkernel pack handler kg [--human]
```

Introspection only; builds an in-memory `VerbRegistry` from every self-registered pack and
returns each pack's verb list (each with `name`, `description`, `visibility`, `"verb"` for
externally callable, MCP-wire verbs, vs. `"subhandler"` for internal DSL-addressable pipeline
steps that never appear on the `request` wire), plus its `note_kinds`, `entity_kinds`, and
`requires` list. An unregistered pack name exits nonzero with `pack "<name>" is not registered`.
This introspection deliberately does **not** enforce the strict-actor gate
(`KHIVE_REQUIRE_ATTRIBUTED_ACTOR=1`) since it never dispatches a verb or touches tenant data; it
works even in a strict-actor deployment with no actor configured, unlike `exec` and the
pending-events drain, both of which do enforce that gate before dispatching anything.

### `backend list` / `backend info <name>`

Enumerates configured backends. The current implementation lists the single default backend
constructed from `RuntimeConfig::default()`; the full multi-backend enumeration (reading
`khive.toml`'s `[[backends]]` entries) is documented in
[docs/multi-backend.md](multi-backend.md), which this admin surface does not yet reflect for
`list`/`info` specifically (`main.rs:174-196`).

---

## 5. Configuration reference

Config file discovery order, `--db` vs. `[[backends]]` semantics, and the full multi-backend
activation rule are covered in [docs/configuration.md](configuration.md) and
[docs/multi-backend.md](multi-backend.md); this guide does not duplicate that content.
