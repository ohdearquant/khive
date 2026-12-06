# kkernel

The khive kernel — a single Rust binary that serves the MCP `request` surface and
provides the admin CLI for database, pack, and versioning operations.

`kkernel` is the only binary khive ships. `kkernel mcp` serves the
[`khive-mcp`](https://crates.io/crates/khive-mcp) `request` tool over stdio (or a
persistent Unix-socket daemon); the rest of the subcommand tree covers everything an
operator needs outside of agent dispatch — schema migrations, KG sync/validate/fetch,
pack introspection, embedding-model lifecycle, and reindexing.

## Install from source

```bash
git clone https://github.com/ohdearquant/khive.git && cd khive
cargo install --path crates/kkernel --locked
```

## Usage

Point an MCP client at the binary's `mcp` subcommand:

```json
{ "mcpServers": { "khive": { "command": "kkernel", "args": ["mcp"] } } }
```

```bash
kkernel mcp                            # stdio, default ~/.khive/khive.db
kkernel mcp --daemon                   # persistent warm daemon over a Unix socket
kkernel mcp --db :memory:              # ephemeral in-memory database
kkernel mcp --pack kg --pack gtd       # explicit pack list (default: full production set)
kkernel mcp --actor my-project         # default namespace for unscoped ops
```

Run a verb DSL expression directly — the same syntax the `request` tool accepts —
without going through an MCP client:

```bash
kkernel exec 'knowledge.stats()'
kkernel exec 'knowledge.index(rebuild_ann=true)'
kkernel exec '[knowledge.list(limit=5), knowledge.stats()]'
kkernel exec --pending-events          # cron-friendly: fire due scheduled_event notes
```

## Subcommands

| Subcommand | Purpose                                                                                                |
| ---------- | ------------------------------------------------------------------------------------------------------ |
| `mcp`      | Serve the MCP `request` surface — stdio, `--daemon`, or a registered transport                         |
| `exec`     | Run a verb DSL expression (or `--ops-file batch.jsonl`) through the pack registry                      |
| `sync`     | Build a working SQLite database from `.khive/kg/*.ndjson` sources                                      |
| `kg`       | `validate` / `init` / `fetch` / `update` / `export` / `import` / `status` / `hook` — KG versioning ops |
| `db`       | `migrate` / `check` — apply or report pending schema migrations                                        |
| `pack`     | `list` / `handler <name>` — introspect registered packs and their verb surface                         |
| `engine`   | Embedding-model lifecycle: list, status, migrate, drift-check                                          |
| `vector`   | Vector store capabilities and orphan sweep                                                             |
| `reindex`  | Rebuild embedding vectors and FTS documents for entities, notes, and knowledge atoms                   |
| `backend`  | `list` / `info <name>` — inspect registered storage backends                                           |

All subcommands emit JSON on stdout by default (for piping/parsing); pass `--human`
where supported for a readable table. `kkernel kg`, `kkernel sync`, and the NDJSON-to-SQLite
rebuild logic they wrap live in [`khive-vcs`](https://crates.io/crates/khive-vcs) and
[`khive-vcs-adapters`](https://crates.io/crates/khive-vcs-adapters); `kkernel`'s own
`kg/` module is a thin CLI wrapper over those libraries.

`kkernel kg export` publishes one archive through an exclusive temporary sibling, retaining
non-UTF-8 filenames and ordinary destination replacement. It refuses every pre-existing
temporary entry and checks file sync before rename. Unix uses `khive-fs` and syncs the held
parent directory after rename; parent-directory sync is Unix-only. A directory-sync error can
leave the new archive installed. Failed writes, file syncs and renames remove the temporary
owned by that attempt, reporting any cleanup failure alongside the original error. An
incumbent temporary is never removed. Callers must serialize exports sharing the same names;
newly created ancestor directories are not recursively synced.

### Checking a live database

`kkernel db check --config khive.toml` reports every selected backend before deciding
its exit status. It can read committed live-WAL schema state through a read-only
connection. The database and WAL are not written; SQLite may update shared-memory
reader slots. `inspection_mode: "wal_reader"` names that access mode, not proof of a
running daemon.

A nonempty WAL without usable shared memory is reported as `recovery_required`;
other inspection failures are `unavailable`. An unreadable backend has null
`current_version` and `pending`, an `inspection_error`, and never a fabricated
version zero. Page-accounting and requested-integrity errors retain any readable
schema version as `page_error` and `integrity_error`. An incomplete JSON report has
`complete: false`. Both JSON and `--human` output still include the other backends.

An incomplete inspection exits nonzero even without `--strict`, after printing the
report. `--strict` additionally rejects non-current or noncanonical schemas and
reported integrity problems. A missing database keeps its existing version-zero
report without being created. Frozen-snapshot checks, topology selection and alias
validation retain their existing rules. Recover a writable copy or supply a complete
frozen snapshot; never delete a live shared-memory sidecar to make a check pass.

### Updating a remote commit

`kkernel kg update origin --ref v2 --repo .` resolves a remote Git ref to its full
40-character commit SHA and writes only that remote's `commit` in the existing
`.khive/kg/schema.yaml`. The JSON receipt includes `remote`, `requested_ref`,
`previous_commit`, `commit`, and `updated`. Annotated tags are peeled to a commit;
tags that name trees or blobs refuse.

```yaml
format_version: "2.0.0"
remotes:
  - name: origin
    url: /path/to/remote.git
    ref: main
    commit: "1111111111111111111111111111111111111111"
```

Use either `url` (a Git URL or a local repository path) or `repo: owner/name` (a
GitHub shorthand), never both. Relative local paths are resolved against `--repo`,
which defaults to the current directory. Omitted `--ref` uses the selected remote's
`ref`, then its `HEAD`; it does not assume a branch named `main`. Ref input must be
one branch/tag/ref name or full SHA, without refspec destinations, wildcards or
revision expressions. A malformed or unsupported schema, missing/duplicate remote,
unresolvable ref, or non-commit object leaves the original schema intact.

This Git `commit` is independent of the optional SHA-256 archive `pin`. Update does
not change that pin, `khive_version`, other schema values, NDJSON, cached archives,
or a database. Current `kg fetch` still takes explicit `--url`/`--ref`/`--pin`
arguments; it does not load schema remotes. `kg init` creates `.khive/kg/schema.yaml`
when absent and preserves an existing regular schema and its pins.

Successful edits preserve YAML values but normalize formatting and discard comments.
An unchanged commit returns `updated: false` without rewriting any bytes. Updates
use a unique temporary Git repository and a sibling staged schema file. Concurrent
updates refuse while `.khive/state/kg-update.lock` is held; retry after the other
command completes. Detected intervening schema edits refuse too, but external
editors that ignore that lock are not covered by an atomic compare-and-swap. Files
are synced before publication, and the schema directory is synced on Unix. If
durability confirmation fails after publication, the error explicitly says the new
commit was published; inspect the schema before retrying.

## Configuration

Resolution precedence for the default namespace: `--actor` > `--namespace` (legacy alias) >
`[actor] id` in a `khive.toml` config file > `"local"`. Config file search order when
`--config` is not given: `./khive.toml`, `./.khive/config.toml`, `~/.khive/config.toml`.
`~/.khive/.env` is loaded into the process environment at startup if present (real env vars
take precedence). It is skipped when `KHIVE_ACTOR`, `KHIVE_NAMESPACE`, or any `--actor` or `--namespace`
argument (including one after `--`, such as the daemon arguments of `kkernel supervisor launch`)
names an agent actor (`agent:` prefix, any case, leading whitespace
ignored), or when `KHIVE_LOAD_DOTENV` is `0`, `false`, `no`, `off` or an unrecognized value; when
the file exists, startup prints one line saying why.

| Environment variable              | Effect                                                        |
| --------------------------------- | ------------------------------------------------------------- |
| `KHIVE_DB`                        | Database path (also `kkernel mcp --db`)                       |
| `KHIVE_ACTOR` / `KHIVE_NAMESPACE` | Default namespace (also `--actor` / `--namespace`)            |
| `KHIVE_NO_EMBED`                  | Disable local embedding model                                 |
| `KHIVE_PACKS`                     | Pack-list override (after `--pack`, before `[runtime].packs`) |
| `KHIVE_CONFIG`                    | Path to the TOML config file (also `--config`)                |
| `KHIVE_LOG`                       | Log level for stderr (JSON results on stdout are unaffected)  |
| `KHIVE_BRAIN_PROFILE`             | Brain profile for feedback routing and recall boosting        |

Two feature flags gate optional functionality, both pass-through to `khive-mcp`:
`bench-embedder` (deterministic hash embedder for benchmarking, never enabled in release
builds) and `channel-email` (SMTP/IMAP polling loop, inert without `KHIVE_EMAIL_*` env vars).

The agent, telemetry and web packs are the optional features `pack-agent`, `pack-telemetry` and
`pack-web`. All three are off by default; enable the ones you want with `--features` (the operator
build, `make build-local`, enables all three). A build without one does not link that pack: it is
absent from the pack list the server reports, and naming it in `--pack` or `KHIVE_PACKS` is refused
as an unknown pack.

Two command-line features are also off by default and on in the operator build. `kg-adapters`
adds JSON, NDJSON, CSV, TSV and BibTeX input to `kkernel kg import`; without it `kg import` reads
native khive-kg archives and refuses any other format, named or inferred from the file extension,
before it reads the source. `repo-showcase` adds `kkernel repo export` and `kkernel repo build`,
which write offline repository showcase bundles.

## Where this sits

`kkernel` sits at the top of the storage dependency chain — it depends on every pack crate
(`khive-pack-kg`, `-gtd`, `-memory`, `-brain`, `-comm`, `-schedule`, `-formal`, `-knowledge`,
`-session`), `khive-mcp` (the server library it serves), `khive-vcs` / `khive-vcs-adapters`
(KG versioning and import/export), and the core storage stack (`khive-runtime`,
`khive-db`, `khive-storage`, `khive-types`, `khive-score`). Its `_pack_links` module force-
references each pack crate so the linker keeps their `inventory::submit!` verb registrations
in the final binary — dependency alone is not enough for that to happen.

Governed by [ADR-016](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-016-request-dsl.md)
(request DSL), [ADR-049](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-049-khived-daemon.md)
(the `--daemon` warm runtime), and [ADR-027](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-027-dynamic-pack-loading.md)
(pack self-registration via `inventory`).

## License

Apache-2.0.

See [coordinated entity reranking](docs/cosine-rerank.md) for opt-in cosine scoring
across compatible backend vector spaces.

See [automatic embedding](docs/automatic-embedding.md) for serving policy across
MCP, exec, and explicit reindexing.
