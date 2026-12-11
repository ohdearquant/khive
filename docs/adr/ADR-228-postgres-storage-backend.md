# ADR-228: Postgres Storage Backend

- **Status:** Accepted 2026-12-10
- **Date:** 2026-12-10
- **Issue:** [#7697](https://github.com/ohdearquant/khive/issues/7697)

## Context and scope

Issue #7697 asks for a Postgres backend. A hosted service runs khive on a serverless platform: each request may land on a fresh instance with no shared local disk, and several instances run at once, so a SQLite file and its single writer cannot serve it. The service keeps two graphs, a small knowledge graph (definitions, forms, procedures and their versions) and an unbounded graph of private work records that must sit in a managed Postgres under that database's access control, backup and audit. SQLite stays unchanged on a developer's machine.

### Requirements (issue #7697, verbatim)

R1. Backend choice by configuration. One setting (for example a database URL) selects SQLite or Postgres at start. Every verb of the loaded packs behaves the same on both. A verb a backend cannot serve refuses with a named error; it never silently returns less.

R2. The packs this user needs first: `kg` (entities, notes, edges, `search`, `neighbors`, `context`, `apply_changeset`), `charter`, `forms`, `operation`, `knowledge`. `memory`, `gtd`, `comm`, `brain`, `session` can follow.

R3. Search parity. Text search, vector search and their fusion return the same ranked hits on both backends for the same data, within a stated tolerance. If the Postgres backend uses the database's own text search and a vector extension, the draft asks that the ranking difference from SQLite be measured and published, since a caller relies on a definition lookup being exact.

R4. Exact lookup. Fetch by id, by key and by exact name must be exact and index-backed on Postgres, independent of the ranked search path. The user's lookup endpoint (a term in the context of one procedure type returns its one precise definition) depends on this and not on ranking.

R5. Stateless connections. The backend works through a transaction-mode connection pooler: no session state, no prepared statements that outlive a transaction, no advisory lock held across requests, no LISTEN. A cold instance opens, serves one request and closes without a warm-up step that loads an index into memory.

R6. Many writers. Several processes write to the same database at once, with the conflicts SQLite's single writer currently prevents handled by the database (transactions, unique constraints, optimistic preimage checks as `apply_changeset` already does).

R7. Versions are first-class and immutable. A stored procedure version, once approved, cannot change; a later version is a new row linked to the earlier one. An answer computed from a version can name that version by a stable id, and the version can be fetched years later exactly as it was. The user will record, with every answer, the version it used, and replay from it.

R8. Namespace isolation enforced by the database. The two graphs sit in separate schemas or under row-level security, so a reader granted the knowledge graph cannot read the private graph even with a wrong query. khive's own namespace visibility stays; this asks that it can be backed by the database's enforcement too.

R9. Schema placement. All khive tables live in one named schema the user chooses, so khive can share a database with other applications and be granted, backed up and dropped as a unit.

R10. Migrations. The same pack schema plans drive both backends through the existing `postgres` slot. A migration is forward-only, idempotent, and safe to run from two instances at once (one wins, the other waits or skips).

R11. Moving data. An export from SQLite and an import into Postgres (and back) that preserves ids, edges, versions, events and timestamps, so a graph built locally is published to the hosted store, and a hosted graph can be copied down for offline work. `apply_changeset` over canonical NDJSON may already be this; the draft asks that it be stated and tested as the supported path.

R12. Read-only mode. A service can open the store read-only with a database role that has no write grant, and every read verb works.

R13. Maintenance. The file-specific operations (`copy_database`, WAL pinning, checkpoint, vacuum capacity) either have a Postgres meaning or refuse by name on that backend. Reindex works on Postgres and reports counts as it does on SQLite.

R14. Tests. The storage trait test suites run against both backends in CI, with Postgres from a container.

Out of scope per the issue: a distributed or multi-region store, any change to the MCP surface or the verb catalog, and any performance target beyond a two-hop `context` call on a graph of 500,000 entities answering in well under a second from a cold instance.

### What the code holds today

- `BackendKind` has two variants, `Sqlite` and `Memory` ([`engine_config.rs`](../../crates/khive-runtime/src/engine_config.rs)). `KhiveRuntime` holds khive-db's `StorageBackend` ([`runtime.rs`](../../crates/khive-runtime/src/runtime.rs)), as does `BackendHandle` ([`backend_handle.rs`](../../crates/khive-runtime/src/backend_handle.rs)).
- The `postgres` migration slot the issue cites is a field of khive-db's `ServiceSchemaPlan` ([`migrations.rs`](../../crates/khive-db/src/migrations.rs)), which khive-db's own service schemas use. Packs declare their tables through `SchemaPlan` ([`pack/traits.rs`](../../crates/khive-runtime/src/pack/traits.rs)), which has no Postgres slot. So R10's slot exists for the core service schemas only.
- `SqlStatement` carries SQL text and parameters with no dialect ([`types/sql.rs`](../../crates/khive-storage/src/types/sql.rs)). `SqlAccess` exposes `database_path()` and `copy_database()`, and `TopLevelMaintenance` names `PRAGMA wal_checkpoint(TRUNCATE)` ([`sql.rs`](../../crates/khive-storage/src/sql.rs)).
- The runtime's atomic write path builds its statements with khive-db's SQLite statement builders: [`atomic_prepare.rs`](../../crates/khive-runtime/src/atomic_prepare.rs) imports them from `khive_db::stores` (attachment, entity, event, graph, note, text), and [`note_write.rs`](../../crates/khive-runtime/src/note_write.rs) calls the note and text builders directly.
- Three invariants rest on SQLite's single writer. An operation's record sequence is dense because a trigger compares each new sequence with `MAX(sequence) + 1` of the same operation ([`003-operation-records.sql`](../../crates/khive-pack-operation/sql/003-operation-records.sql)). An entity key is claimed by `INSERT ... WHERE NOT EXISTS` on `entity_keys` ([`stores/entity.rs`](../../crates/khive-db/src/stores/entity.rs)). List cursors read insertion order from `AUTOINCREMENT` ledgers assigned in the inserting transaction ([`013-list-cursor-sequences.sql`](../../crates/khive-db/sql/013-list-cursor-sequences.sql)). Under concurrent writers each of these can admit two rows that SQLite would have serialized.
- Procedure versions are already immutable rows. `operation_definitions` is keyed by namespace, definition id and version, keeps the definition bytes, its source bytes and digest, and refuses a second insert of a key, any update and any delete by trigger ([`001-operation-definitions.sql`](../../crates/khive-pack-operation/sql/001-operation-definitions.sql)). The other operation pack tables carry the same refusals.

## Decision

### Backend selection and identity (R1, R9, R12, R13)

`BackendKind` gains `Postgres`, which every build parses, as `[storage.blob] backend = "s3"` is parsed without the `blob-s3` feature; the Postgres backend code is compiled only with a `postgres` Cargo feature that is off by default, and a build that does not open Postgres stores refuses the kind by name at config load. The Postgres backend lives in a new crate, `khive-db-postgres`; khive-db stays the SQLite backend. Configuration is a `[postgres.<backend>]` table naming the environment variable that holds the database URL and a schema, beside the backend's own `read_only` flag; the URL is never written in the config file. The schema name is a validated SQL identifier, and every table, index, sequence and trigger is qualified with it; the backend never changes `search_path`. The URL's password never appears in `Debug` or `Display` output or in any error text, and neither does any query parameter value: the parser refuses the `password` and `sslpassword` parameters in any letter case, and the formatters print `***` for every value.

A backend identity replaces the file path as the way callers tell stores apart. On Postgres, `copy_database`, WAL pinning, checkpoint and vacuum capacity refuse with a named error and run no SQLite statement. `reindex` runs on Postgres and reports counts as it does on SQLite.

A verb or storage operation the Postgres backend does not yet serve refuses with a named error before any statement runs. Read-only mode runs no DDL and no repair, checks the schema version with reads only, runs every transaction `READ ONLY`, and refuses a write before it reaches the database.

### Dialect (R1)

The SQL dialect is a property of the access seam: `SqlAccess::dialect()` and `BackendHandle::dialect()`, SQLite by default. `SqlStatement` keeps its shape. A statement builder that writes SQLite text is chosen by the dialect of the store it is given, so a Postgres store never receives SQLite text; a builder with no Postgres form refuses by name.

### Migrations (R10)

The pack `SchemaPlan` gains a `postgres` migration list beside its SQLite one, and the same pack plan drives both backends. `ServiceSchemaPlan` is left as it is. Postgres migrations are forward-only and idempotent, recorded in a ledger table in the configured schema, and serialized across concurrent runners by a transaction-scoped advisory lock taken inside the migration transaction, so no lock outlives it.

A pack migration runs as the role the store connects with, and that role is what keeps it inside the store schema: it is never a superuser and owns no object outside the store schema, so Postgres refuses a `DROP` or `ALTER` of another schema's objects. After each pending migration the runner reads the system catalogs and refuses, rolling the call back, when the migration created or changed an object outside the store schema or one with no schema. A dropped object leaves no catalog row, so that read cannot see a drop; the role is the control for drops. The read runs only when a migration is pending, so an open with every migration recorded runs no catalog query. A runner that refuses to migrate as a superuser or as the owner of another schema is follow-up work.

### Connections (R5)

Each statement is prepared unnamed inside the transaction that runs it. The backend keeps no session state, takes no lock that outlives a transaction, uses no `LISTEN`, and loads no index at open: a cold instance opens, serves one request through a transaction-mode pooler and closes.

### Exact lookup (R4)

Lookup by id, by key and by exact name reads B-tree and unique indexes with the comparison rules SQLite applies, and never passes through ranked search.

### Concurrent writers (R6)

Writes run in `READ COMMITTED` transactions, with unique constraints and the optimistic preimage checks `apply_changeset` already makes. Each single-writer invariant above gets a Postgres form that holds under concurrent writers: an operation's next record takes a row lock on that operation and a unique constraint on its sequence; an entity key claim rests on a unique constraint over live keys, its conflict mapped to the error SQLite gives; list cursors use a keyset order bounded by the reading snapshot, so a row committed late is never skipped. The list cursor token contract is checked at source before that change and stated in it. A database error with no mapping refuses by name; it never passes through as success. No lock covers the whole database.

### Versions (R7)

The immutable version table R7 asks for is `operation_definitions`: a procedure version is a row keyed by namespace, definition id and version, its predecessor is the next lower version of the same definition id, and its digest names its exact bytes. The Postgres schema carries the same table and the same refusals of a repeated insert, an update and a delete, as triggers. An answer names the version it used by definition id, version and digest, and fetching that key returns the row as stored, on either backend.

### Isolation (R8)

The knowledge graph and the private graph live in separate schemas of one database, each opened as its own khive store, with distinct role grants: a role granted the knowledge schema has no usage on the private one. Row-level security is not used. khive's namespace visibility applies above the grants.

### Search (R3)

Postgres search uses the database's own text search (`tsvector`, `pg_trgm`) and `pgvector`, with the filter and visibility rules SQLite applies. The ranking difference from SQLite is measured on a shared corpus and published as a delta table; the tolerance is set after the first measured table, not before. Until that change lands, search on Postgres refuses by name.

### Moving data (R11)

One canonical NDJSON format moves a graph in both directions, with a preservation mode that carries ids, edges, versions, events and timestamps exactly. Both directions are tested as the supported path.

### Tests (R14)

The storage trait suites run over SQLite (memory and file) and over Postgres from a container behind a transaction-mode pooler. A Postgres run that is skipped fails the job. Managed database accounts and production credentials are outside the repository.

### Cold start

A serverless instance connects straight to the pooler. The cold two-hop `context` call is measured; a connection proxy or pre-warming is built only if that measurement misses the budget.

## Delivery order

The slices follow the issue's order of use.

1. Read-only knowledge graph (R1, R2 for `kg` reads, R4, R5, R9, R11, R12, and the first parts of R10, R13 and R14). A local SQLite graph is exported to a chosen schema and back without loss, and `kg` reads (`get`, exact lookup, `neighbors`, `context`) are served by cold instances through a transaction-mode pooler under a role with no write grant. Search, writes and file maintenance refuse by name.
2. Versions (R7) on both backends. Slice 2 brings `operation_definitions` to Postgres ahead of the rest of the operation pack, which stays in slice 6.
3. The private graph (R6, R8): concurrent writers and schema isolation.
4. Search parity (R3) with the published delta table.
5. Maintenance parity (R13): `reindex` counts and the named refusals.
6. The remaining packs (R2): `charter`, `forms`, `operation` and `knowledge`, then `memory`, `gtd`, `comm`, `brain` and `session`. Each pack's footprint is inventoried at source before its change.

### Slice 1 pull requests

1. Configuration, backend identity and dialect. `KhiveConfig` gains the `[postgres.<backend>]` settings table, `BackendKind` gains `Postgres`, the dialect is added to `SqlAccess` and `BackendHandle`, and the unsupported-operation errors are named. Every exhaustive match on `BackendKind` in khive-mcp gains a Postgres arm that refuses by name, and every `BackendConfig` and `KhiveConfig` literal compiles unchanged. In khive-db the SQLite stores, pool, SQL files and migrations are unchanged; its one code change is the `dialect()` method its `SqlAccess` implementation gains, which forwards to the wrapped SQLite access, and its core method inventory test counts that method. Tests: URL parsing, password and query value redaction, schema identifier validation, backend identity.
2. The `khive-db-postgres` crate: the client, migrations with the advisory lock, the core and `kg` schema, read-only open, and the named maintenance refusals; a CI job with Postgres and a transaction-mode pooler in containers. A default build pulls in no Postgres dependency.
3. Read-only core stores on Postgres (entities, graph, notes, events) and the storage trait suites run over both backends.
4. Runtime composition: a Postgres runtime opens without building a SQLite store or running startup DDL in read-only mode, and `kg` reads are served; unserved verbs refuse by name.
5. The preservation mode of canonical NDJSON, export and import in both directions, and the round-trip test.

### The SQLite path

No slice changes khive-db's stores, pool, SQL files, WAL handling or the SQLite migrations. Each slice shows it: khive-db's tests run unchanged with no Postgres service, a default-feature dependency tree of `khive-db` and `khive-runtime` contains no Postgres crate, and a fixture SQLite store opens with the same schema and the same `kg` read output before and after the slice.

## Consequences

- A deployment chooses its backend at start; a developer's SQLite store behaves as before.
- Every statement builder the runtime uses gains a dialect choice, and a builder without a Postgres form is a named refusal rather than a runtime syntax error.
- The operation pack's version table becomes the cross-backend record of procedure versions.
- Each pack moves to Postgres as its own change, with its footprint measured first.

## Risks

- SQLite coupling not yet found in the runtime or the packs shows up as a Postgres syntax error or an attempt to open a file. The named refusal for an unserved builder makes it visible at the call.
- A pooler in transaction mode rejects a statement that outlives its transaction or a session setting. The pooler is in CI from the first Postgres change.
- A concurrent write path that relied on the single writer without being listed above admits a duplicate. The multi-writer test of slice 3 covers each listed invariant and any found later.
- A round trip drops or truncates a field. The round-trip test compares every record and timestamp.
- The cold two-hop `context` call misses its budget. It is measured in slice 1, and the plan changes on the measurement.

## Amendment 2 (2026-12-11): a bound runtime keeps an in-memory SQLite store

- **Status:** Accepted 2026-12-11 (#7737)

Slice 1 pull request 4 read:

> Runtime composition: a Postgres runtime opens without building a SQLite store or running startup DDL in read-only mode, and `kg` reads are served; unserved verbs refuse by name.

It now reads:

> Runtime composition: a runtime bound to a Postgres project keeps an in-memory SQLite store with no file as its own backend, and a served verb that reaches that store is refused by name. It runs no DDL against the project in read-only mode, `kg` reads are served from the project, and unserved verbs refuse by name.

Reason: the instance this serves has no shared local disk and needs every verb to work or refuse by name (R1); an in-memory store with no file behind that refusal meets both, and a runtime with no SQLite store at all is tracked in #7731. The in-memory store's startup DDL measured 19.8 ms of a 20.2 ms cold open to the first served read (median of 25 rounds, #7737).
