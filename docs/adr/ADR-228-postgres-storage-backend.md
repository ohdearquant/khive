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

> **Implementation of R14.** The issue specifies a container. The [test contract](#tests-r14) below also permits an isolated installation on the CI runner.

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

A pack migration runs as the role the store connects with, and that role is what keeps it inside the store schema: it is never a superuser and owns no object outside the store schema, so Postgres refuses a `DROP` or `ALTER` of another schema's objects. After each pending migration the runner reads the system catalogs and refuses, rolling the call back, when the migration created or changed an object outside the store schema or one with no schema. A dropped object leaves no catalog row, so that read cannot see a drop; the role is the control for drops. Six catalogs can be read only by a superuser on Postgres 17 (`pg_authid`, `pg_largeobject`, `pg_statistic`, `pg_statistic_ext_data`, `pg_subscription` and `pg_user_mapping`): the read leaves out each of them the role cannot read and reads in its place the catalog that records the same writes, and it refuses the migration, naming the catalog, when the role cannot read any other one. Data written into a large object that already exists changes only `pg_largeobject`, so a role that cannot read it does not see that write. An `ALTER ROLE` that renames or changes the attributes of a role the migrating role administers changes only `pg_authid`, so that write is not seen either. The read runs only when a migration is pending, so an open with every migration recorded runs no catalog query. A runner that refuses to migrate as a superuser or as the owner of another schema is follow-up work.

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

A store needs `pg_trgm` to open, because the text search migration creates it; `pgvector` is needed only by vector writes, so the first vector write creates it inside its own transaction where the role may and is refused with a message naming the extension where it may not, and vector reads with no stored vectors return no hits.

### Moving data (R11)

One canonical NDJSON format moves a graph in both directions, with a preservation mode that carries ids, edges, versions, events and timestamps exactly. Both directions are tested as the supported path.

### Tests (R14)

The storage trait suites run over SQLite (memory and file) and a live PostgreSQL 17 server. Run the PostgreSQL suite twice, once directly and once through a transaction-mode pooler. A skipped PostgreSQL run on either path fails the job. A container or an isolated installation on the CI runner can supply the server. CI installs PostgreSQL from the PostgreSQL package repository on the runner because Docker Hub refused anonymous image pulls. Managed database accounts and production credentials are outside the repository.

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

## Amendment 1 (2026-12-11): shared projects, one writer, tenants and pack tables

- **Status:** Accepted 2026-12-11 (#7735)

The first production use is a host application that embeds khive behind its own MCP server, with several people on one shared project, most of them reading. This amendment records the decisions that use needs, under _Decisions_, and the design each one implies in the sections after it. A paragraph marked _proposed_ is a shape that its first change may still revise, stating the revision here.

### Decisions

1. **Packs are backend-agnostic, and each pack binds to its own backend.** The binding is the existing per-pack setting: `[packs.<pack>] backend` names a `[[backends]]` entry (ADR-028, `PackConfig::backend` in [`engine_config.rs`](../../crates/khive-runtime/src/engine_config.rs)). One runtime can hold `kg` on a Postgres project and other packs on SQLite.
2. **A project can be shared.** A project is one database and one schema. Several khive runtimes on different machines can bind to the same project, and each binding is either read-only or read-write.
3. **One writer per project, for now.** A project admits exactly one read-write khive runtime; every other binding to it is read-only. The concurrent-writer work of R6 stays underneath as the safety net. The list under _Before the one-writer rule lifts_ is what must change before a second writer is admitted.
4. **Namespaces are enforced from now on**, at the three layers stated below.
5. **A tenant is one Postgres schema.** The `namespace` column stays, for divisions inside a tenant. Scale beyond what one schema per tenant carries (sharding) is out of scope.
6. **The multi-tenant base moves into this repository**, in the shape proposed below, once this amendment is accepted.
7. **Pack order after `kg`:** `forms`, `operation`, `charter`, `knowledge`, `memory`, `comm`, `gtd`, then the rest. This replaces the order of delivery item 6.

### Read-only bindings

A binding's access is `read_only` on its `[[backends]]` entry. A read-only binding is enforced twice: its database role has no write grant (R12), and khive refuses every write verb on that binding by name before any statement reaches the database. A write verb whose concept lives on a read-only main backend refuses by name in the same way; it is never redirected to another backend.

A read-only open runs no DDL and creates nothing. It checks the core ledger and the pack ledger with reads alone. A missing ledger where migrations are declared refuses with the core path's wording: open it read-write once.

Readers and caches. A runtime bound read-only to a project shares it with a writer on another machine, so nothing it holds in memory is current. A read-only binding serves committed state read from the database on every read. Any cache on a Postgres binding, read-only or read-write, is either off or checked against the database on each read before it answers. The inventory of the runtime's and the packs' caches in front of a Postgres binding is a slice 1 item, done before readers are served; the list under _Before the one-writer rule lifts_ keeps only the caches on the writer's side.

Audit rows (proposed). A dispatch on a runtime with no writable main backend cannot write its audit row to the shared project. The row goes to the runtime's own writable backend when it has one. When it has none, the row is emitted as a structured log record with the same fields, and the runtime reports its audit as not durable. A read is never refused for lack of an audit sink.

### The writer claim

The read-write runtime of a project holds a claim row. The claim works through a transaction-mode pooler: it uses no session state and no advisory lock that outlives a transaction, and only the database clock.

- Table `{schema}.khive_writer_claim (project TEXT PRIMARY KEY, holder TEXT NOT NULL, host TEXT NOT NULL, claimed_at TIMESTAMPTZ NOT NULL, heartbeat_at TIMESTAMPTZ NOT NULL, expires_at TIMESTAMPTZ NOT NULL)`. `holder` is a random id minted at process start.
- A read-write open takes the claim in one transaction. It reads the row and refuses at once when the row names another holder and has not expired. Otherwise it locks the row for update, which waits for every write transaction still holding the row's shared lock, and then runs an insert that, on conflict, replaces the row only where `expires_at <= clock_timestamp()` or `holder` is the caller's own, returning the holder. No row returned means another runtime holds the project. The open refuses with a named error that carries the holder, its host, and how long ago it claimed and last heartbeat.
- The holder renews the claim every third of its lease (default lease 60 seconds) with one update keyed on the project and its own `holder`, whether or not the row has expired. An expired row that still names the holder, as after a process was suspended past its lease, therefore renews in place. Only an update that changes no row, because the row is missing or names another holder, means the claim was lost: from then on the runtime refuses every write by name and does not take the claim back on its own.
- Every write transaction first reads the claim row `FOR KEY SHARE`, a shared row lock that the holder's own renewal does not wait for, because the renewal changes no key column. The read is keyed on the runtime's own `holder` and `expires_at > clock_timestamp()`. The check takes the clock at the read, not `now()`, which is the time the transaction began: a transaction begun before expiry whose read comes after it fails the read. When the read finds no row, the same transaction makes the renewal update above; a renewed row is locked until commit and the write proceeds, and an update that changes no row marks the claim lost and the write refuses. Either lock is held until commit, and a takeover locks the row for update before it replaces it, so it waits for every write that passed the check. A runtime whose lease lapsed while it was paused renews before it writes, unless another runtime has taken the project in the meantime, in which case it writes nothing.
- A clean close deletes its own row. A dead writer's claim expires after the lease.

The two-writer acceptance test becomes: the second read-write open is refused, naming the first.

The shared-project acceptance test stands beside it: three runtimes on one schema, one read-write and two read-only. Every `kg` read verb answers on the two readers, every `kg` write verb on them refuses by name, and a write through the first is visible to the other two on their next read, with no restart and no reconnect.

### Namespace enforcement

- **Store traits.** Every listing, search and count takes a namespace or a namespace-bound handle. Reads by id are namespace-blind at the store, because ids are unique across namespaces. The runtime's scoped handle, which is what a binding gives a pack, must answer a by-id read of a row outside the caller's visible set as not found. A trait method that reads across namespaces without an explicit list is a defect, and the trait suites gain a test per method.
- **Raw SQL in packs.** A pack statement that does not go through the store traits is a namespace hole until it either moves onto the traits or carries an explicit namespace predicate. Neither the statement renderer nor the CI allowlist can see whether that predicate is present, so the check is a test: each pack's move adds, for every raw statement it keeps on a table with a `namespace` column, a test that a row written under one namespace is neither returned nor changed by the same call made under another, and a kept statement without that test fails the pack's move. The survey of the 24 packs found about 457 raw SQL sites that are not portable as written and 19 sites that call the SQLite backend directly; each is classed and moved pack by pack in the order above.
- **Database.** A tenant is a schema with its own role grants. A namespace stays a column: namespaces are many and cheap, and moving a row between them is an update, while schemas are few and carry grants, backup and deletion. Row-level security is not used. The boundary between tenants is the schema and its role grants, which the database enforces. A namespace divides one tenant and is enforced by khive's code and the tests above, not by the database.

### Storage import rule

A pack crate reaches storage only through the store traits and the `SqlAccess` of its binding. It does not depend on `khive-db`, and it does not call the runtime's SQLite backend. A CI check reads each pack crate's dependencies and its calls to the runtime's backend accessor against an allowlist that names today's sites with their counts. A new site fails the check, and the allowlist only shrinks. At run time the same rule holds without the check: on a bound runtime, a verb that reaches the local backend refuses by name.

### Pack tables (R10)

`SchemaPlan` gains a `postgres` list of versioned migrations beside its SQLite statements: `(version, name, text)`, forward-only, every object named `{schema}.<name>`. The migration struct lives in `khive-storage`, so `khive-db-postgres` does not depend on `khive-runtime`.

The runtime applies the list through the core-store binding, never through the SQLite backend. The binding's store renders `{schema}` as the quoted schema and takes the schema's transaction-scoped advisory lock. It sends each migration text whole, never split on `;`, so a dollar-quoted function body arrives intact. Migration text has every `{schema}` replaced, function bodies and literals included, which is safe because the schema name is validated before the open, and the lexical rule under _Statement text_ applies to run-time statements only. The token has no escape: in migration text `{schema}` always names the schema, so a migration cannot carry that text as a literal of its own, and the store refuses migration text in which a `{schema}` is not followed by `.`, as it refuses such a run-time statement. It records each migration in one ledger table, `{schema}.khive_pack_migrations`, with rows keyed `(pack, version)` and carrying the name and a checksum. The core ledger's rules apply per pack: a missing migration, changed text or an unknown version refuses by name.

A read-only open checks that ledger with reads alone and never creates it. An absent ledger with declared migrations refuses with _open it read-write once_. SQLite column additions and table replacements have no Postgres form: on Postgres, a change to a pack table is its next migration. A pack bound to a Postgres store whose plan has SQLite statements and no `postgres` list refuses at boot, naming the pack.

When a migration is asked to apply and the ledger already holds that `(pack, version)` with the same checksum, the store returns a typed already-applied result, which callers match instead of parsing text.

**Statement text.** Pack SQL names its tables `{schema}.<table>` and writes `?N` placeholders. The store renders both for its dialect. SQLite drops the `{schema}.` qualifier and keeps `?N`; Postgres writes the quoted schema and `$N`. The renderer reads the SQL lexically. It leaves string literals, quoted identifiers, comments and dollar-quoted bodies alone. It refuses by name a bare `?`, a `?0`, and a `{schema}` that is not followed by `.`. `search_path` is never set (R9). A statement that still needs a separate form for each dialect after this rule is the pack's own Postgres form, chosen by `SqlAccess::dialect()`. That covers `json_extract`, `json_each`, `typeof`, `BLOB`, `RAISE` triggers, `IS` comparisons and `rowid` order.

**Moving pack tables.** The canonical NDJSON format gains a record section per pack, declared beside the pack's schema plan: the record kinds, their tables and their column order. Export writes the pack sections after the core ones. Import into a pack's tables requires them empty. Exporting a non-empty pack table whose pack declares no section refuses by name, so a move never silently drops a pack's rows.

### Connections

In slice 1 a Postgres store in `khive-db-postgres` holds one client. A runtime therefore runs one transaction at a time on it, and every statement pays a network round trip. That is the first limit a host serving several readers of one project will meet.

It is replaced, before the shared-project case ships, by a small pool per store. The cap is set per backend in `[postgres.<name>]` and defaults to 4. Each checkout runs exactly one transaction and returns the connection. No session state is kept, so the transaction-mode pooler stays valid, and the cap counts against the pooler's limit for that tenant. Read-only and read-write transactions share the pool, and the writer claim check rides the write transaction. The throughput of SQLite, Postgres direct and Postgres through the pooler is measured on one fixture before the pool lands: read latency, reads per second at 1, 8 and 32 concurrent requests, and entity creates per second.

### The atomic unit on Postgres

`SqlAccess::atomic_unit` asks that its operation complete on the first poll ([`sql.rs`](../../crates/khive-storage/src/sql.rs)), because the SQLite writer is one connection that nothing else may wait behind. An async Postgres driver cannot meet that. On Postgres the operation runs inside one database transaction on one pooled connection, and it may await only its own statements on the connection it is handed. It must not await an embedding, a network call other than that connection, a channel or a timer. The Postgres implementation runs the operation under a deadline and refuses by name if the deadline passes. The write-transaction review table of ADR-091 applies to Postgres callers as it does to SQLite ones.

### Search and vectors on a Postgres binding

The local ANN index (`khive-vamana`) is an on-disk artifact per store. On a shared project each machine's copy would be a stale private copy, so it is off on a Postgres binding. Today these sites build or read it: `khive-pack-knowledge` [`knowledge/vamana.rs`](../../crates/khive-pack-knowledge/src/knowledge/vamana.rs) and `knowledge/vamana/state.rs`, and `khive-pack-memory` [`ann.rs`](../../crates/khive-pack-memory/src/ann.rs), `ann/delta.rs` and `ann/state.rs`. On a Postgres binding these do not run. `memory`'s rotation watchers, its `ann_write_log` and its epoch table are off as well. All vector recall goes through `VectorStore::search` on pgvector, in the tenant's own schema. With one schema per tenant the vector index is per tenant by construction. Inside a tenant, the namespace is a filter on the vector table, not a separate index.

Recall consistency (proposed). A write that `memory` will be asked to recall returns a receipt holding the commit's WAL position, `pg_current_wal_insert_lsn()` read after commit. A recall carrying a receipt is satisfied at once on the primary. On a replica it waits for `pg_last_wal_replay_lsn()` to reach the receipt, bounded by a deadline, and refuses by name at the deadline.

`knowledge` (proposed). The pack's own plan owns `knowledge_atoms`, its domains and its sections on Postgres, through its `postgres` migration list. The FTS5 trigram lexical arm ([`search/lexical.rs`](../../crates/khive-pack-knowledge/src/knowledge/search/lexical.rs)) is replaced by the core Postgres text store, not by a second text mechanism.

`kg` proposals. The conditional event inserts that test `changes() = 1` ([`events_insert_if_changed.sql`](../../crates/khive-pack-kg/sql/events_insert_if_changed.sql), [`event_observations_insert_if_changed.sql`](../../crates/khive-pack-kg/sql/event_observations_insert_if_changed.sql)) keep their SQL in the pack under the statement rule. The `changes()` test is replaced by a check, in Rust, of the rows the preceding statement affected. No new store trait is added for one pack.

### Before the one-writer rule lifts

Each of these is correct today only because a project has one writer:

- Dense sequences taken as `MAX(...) + 1` in three places. Operation records: [`next-record-sequence.sql`](../../crates/khive-pack-operation/sql/next-record-sequence.sql) line 1, checked by the trigger at [`003-operation-records.sql`](../../crates/khive-pack-operation/sql/003-operation-records.sql) line 34. Charter evidence: [`evidence-next.sql`](../../crates/khive-pack-charter/sql/evidence-next.sql) line 1, trigger at [`005-charter-evidence.sql`](../../crates/khive-pack-charter/sql/005-charter-evidence.sql) line 41. Exec runs: [`receipts.rs`](../../crates/khive-pack-exec/src/receipts.rs) line 55. Each needs a row lock on its parent and a unique constraint on the sequence.
- `brain` profile snapshots and implicit mass ([`persist.rs`](../../crates/khive-pack-brain/src/persist.rs) lines 418 to 578, [`fold_gate.rs`](../../crates/khive-pack-brain/src/fold_gate.rs) lines 368 to 436) read, fold and write back with no conflict check.
- A namespace move counts, moves and recounts in one transaction. Under `READ COMMITTED` a second writer can land a row in the source between the last count and the commit. The move primitive takes a lock on the moved tables itself.
- A host's tenancy layer holds in-process locks: the deletion barrier, the eviction lease and the maintenance hold. Each becomes a database lock or a claim row.
- Caches on the writer's side that assume they are the only writer: a value read once, changed in memory and written back, such as a cached sequence, count or folded state. They are inventoried before the rule lifts. Caches on the reader's side are settled under _Read-only bindings_.

### The multi-tenant base (proposed)

A tenant is `(project, schema, access)`: the database URL by reference, the schema name, and read-only or read-write. The namespace set stays the caller's visibility inside the tenant. The pieces a host should not have to rebuild move into this repository:

- tenant id validation, which is the schema name rule (lowercase SQL identifier, at most 63 bytes, no `pg_` prefix);
- a provider contract mapping a tenant to its store, with a refusal mapped to a retryable error;
- a runtime pool keyed by tenant, with a cap, least-recently-used eviction that never evicts a runtime in use, and a bound on concurrent opens;
- a connection cap per tenant;
- create, open and release;
- a deletion barrier;
- migration of every tenant at boot;
- a host's own tables, added through a pack plan;
- the storage entry count.

A host builds a binding in code as well as from configuration (proposed signature):

```rust
pub struct PostgresProject {
    pub url: PostgresUrl,        // parsed; the password never prints
    pub schema: SchemaName,      // validated identifier
    pub access: ProjectAccess,   // ReadOnly | ReadWrite
    pub max_connections: u16,    // pool cap for this store
}

impl KhiveRuntime {
    pub async fn bind_postgres_project(
        &self,
        packs: &[&str],
        project: PostgresProject,
    ) -> RuntimeResult<KhiveRuntime>;
}
```

Tenant creation (`PostgresStore::create`) refuses a schema that already exists, an empty one included, inside the first migration's advisory-locked transaction, so it never creates, migrates or writes into a schema it did not make.

Tenant hard delete drops one schema. It requires the exact schema name, refuses unless the schema carries the khive ledger, and refuses when any object outside the schema depends on one inside it. Only then does it drop the schema with `CASCADE`, so nothing outside it is removed.

A tenant's role holds privileges on its own schema and on nothing else, and that includes any privilege it would reach through role membership or through default privileges. This is a requirement on every deployment of this backend, never an assumption about how the host set up its database. The rules that make it hold (the login role, how a transaction takes the tenant role, and how tenant roles are named) and the tests that one tenant can neither read nor change another tenant's schema are specified in Amendment 3. Until Amendment 3 is accepted, no host binds more than one tenant on one database with this backend.

### Cross-project reads

A pack reads and writes only its own binding's project. Reading a second project is a second, named binding, read-only unless it is that project's writer. No statement joins across projects, and a verb that would need such a join refuses by name.

### Delivery changes

- Slice 1 adds the writer claim, read-only bindings, the pack migration list with its ledger and the statement rule, and the binding opened from configuration and from code.
- Slice 6 follows the pack order above.
- Each pack's move begins with its footprint at source: raw SQL sites, direct backend calls and single-writer sites.

## Amendment 2 (2026-12-11): a bound runtime keeps an in-memory SQLite store

- **Status:** Accepted 2026-12-11 (#7737)

Slice 1 pull request 4 read:

> Runtime composition: a Postgres runtime opens without building a SQLite store or running startup DDL in read-only mode, and `kg` reads are served; unserved verbs refuse by name.

It now reads:

> Runtime composition: a runtime bound to a Postgres project keeps an in-memory SQLite store with no file as its own backend, and a served verb that reaches that store is refused by name. It runs no DDL against the project in read-only mode, `kg` reads are served from the project, and unserved verbs refuse by name.

Reason: the instance this serves has no shared local disk and needs every verb to work or refuse by name (R1); an in-memory store with no file behind that refusal meets both, and a runtime with no SQLite store at all is tracked in #7731. The in-memory store's startup DDL measured 19.8 ms of a 20.2 ms cold open to the first served read (median of 25 rounds, #7737).

## Amendment 3 (2026-12-12): what a move carries besides the six core tables

- **Status:** Accepted 2026-12-13 (#7920)
- **Issue:** [#7775](https://github.com/ohdearquant/khive/issues/7775)

Postgres is the backend production runs on, packs read and write through it without knowing which backend they have, and every record is held to its namespace. A move between backends therefore has to carry everything a store holds, or refuse by name. The preservation stream of R11 carries the six core tables (`entities`, `entity_keys`, `entity_aliases`, `graph_edges`, `notes`, `events` with their observations), and its parity report covers those six only. Pack-owned tables, the vector tables with their model registry, and blob bytes are not moved and do not appear in the report, so a move from SQLite to Postgres loses them without saying so. This amendment states what a move carries.

1. **Every table is classified, or the export refuses.** An export starts with a census of the source catalog, the pattern ADR-189 uses for namespace moves. Each table falls in exactly one class: core (the six), a declared pack table, a vector table (each `vec_<model>` and `_embedding_models`), a derived index (the `fts_*` tables and their row maps, the ANN write log and pending table, ANN state), or bookkeeping (`_schema_migrations`, the database id table, pack migration ledgers). Any other table refuses the export before its first line, naming the table and, when one owns it, the pack. A table of a pack that is not loaded refuses the same way. Bookkeeping is recreated at the target, not carried: the target's own migrations write its `_schema_migrations` and pack migration ledgers, and the target keeps its own database id. The SQLite and Postgres migration lists of core and of each pack are numbered separately, so the stream header records the source dialect, its schema version and the ledger version of each pack whose tables it carries, and import refuses by name unless those are the versions the importing build itself writes for that dialect.

2. **Pack tables are declared by the pack.** A pack carries a table by declaring it beside its schema plan: the table name, the ordered key columns, the namespace column, and two statements in the statement form of this ADR (`{schema}.<table>`, `?N`), an export `SELECT` ordered by the key and an import `INSERT`; a table holding a JSON column also names the id column point 10 requires. The transfer loop renders them for each dialect and runs them, so no pack SQL lives in `khive-db` or `khive-db-postgres`. A declared table must appear both in the pack's SQLite statements and in its Postgres migration list, or the declaration is refused when the pack registers. A declaration with no namespace field is refused at registration. A table may be store-scoped only when its declaration says so and gives a one-line reason; the parity report keeps store-scoped tables under their own key, outside the namespace map. An export limited to some namespaces refuses when a declared store-scoped table has rows, unless the caller names those tables as omitted and the summary counts them.

3. **Vectors travel raw.** Each vector row carries its model key, dimension, metric, subject id, namespace, kind, field and its values as little-endian float32. Re-embedding is not a move: it needs the same model at the target, costs an inference pass over the corpus, and a different model is a different index. Import refuses by name a model key that the target already holds with another dimension or metric. Until the Postgres vector store lands, import refuses a stream with vector rows unless the caller passes `vectors = omit`; the summary and the parity report then record the omitted rows per model.

4. **Blobs are referenced, not carried.** Attachment rows travel in the stream; blob bytes do not. Before any row is written, import checks that every referenced hash is present in the target blob store and refuses by name with the missing hashes. A separate step copies bytes from store to store by content hash, checks each hash on write, and can be run again after an interruption.

5. **One source state, one transaction.** The census and every table read of an export run inside one read transaction on the source (a single read transaction on SQLite, `REPEATABLE READ READ ONLY` on Postgres), so the stream is one state of the store; an exporter that cannot hold such a transaction refuses. At the target, the census and the blob hash check run before the first write, and the core rows, pack rows and vector rows then commit together in one transaction into an empty store.

6. **Identity columns.** On Postgres, every sequence or identity column of a carried table is set past the highest imported value inside the import transaction, so the next ordinary insert succeeds.

7. **Derived indexes.** Where the target maintains an index on insert (the Postgres `tsvector` columns and their GIN indexes), there is nothing to rebuild, and the declaration says so for each index. Where it does not (the SQLite `fts_*` tables, ANN state), import writes a pending-rebuild row in bookkeeping inside the row transaction; a named rebuild step after commit, safe to run again, clears it. While that row is set, search verbs on the store refuse by name and a move does not switch traffic to it.

8. **Format and report.** The stream begins with a header line naming its format (2) and its tables. A stream with no header is format 1 and imports as the six core tables; the move command refuses it, and the plain import verb still reads it. The parity report is keyed by table name (`core:<table>`, `pack:<pack>.<table>`, `vector:<model_key>`), with a row count and a BLAKE3 hash per namespace. A vector hash begins with the model's dimension and metric and then takes each row in key order, the subject id, kind and field first and then the raw float32 bytes, so a vector that ends up under another subject, or a model with another metric, changes the hash. Export writes to a sink line by line.

9. **The stream is as sensitive as the store.** It holds session and tool tables. An export to a file creates it in one step that fails when the path already exists and does not follow a symbolic link at the last component (an exclusive, no-follow create with mode 0600), and writes the stream through that open file, so the stream never lands in a file whose permissions it did not set; no row content reaches a log or an error: an error names the table and the line number in the stream and never a key value. The one exception is the refusal list of point 10, which names each row by the id point 10 defines and is written only to the command's own output.

10. **Values a transfer refuses.** JSON columns, note properties among them, cross as parsed values. Object member order, whitespace and equivalent escaping may change. Every member, null, array element order, string code point, value type and integer or floating kind is kept. A move refuses when a row holds a value the destination cannot keep exactly: a value that is not valid JSON, an object with a duplicate key after decoding, a nonfinite number, a number whose value or integer or floating kind does not survive a round trip, or, toward a Postgres destination, a string holding U+0000: the Postgres backend stores these columns as text but reads them as `jsonb` in indexes, queries and property writes, and `jsonb` cannot hold U+0000. Export checks every value of the source inside its read transaction before its first line, and import checks every line before its first write. Either refusal lists every offending row and leaves source and destination unchanged. Each entry gives the table, the row's id, the field and the rule broken, and nothing else: no other column and never the offending value. The id is the row's primary id. An id is shown in the list only when it is a UUID in the 36-character lowercase hyphenated form in which the store writes entity, note, event and edge ids (each of those id types is a UUID in khive-storage). This checks the id's form, not its origin: an id in that form that a caller or an import stream supplied is shown like one the store generated, since the store records no difference between them. An id in the list is therefore always 36 characters of that fixed form and never free text. A row or line whose id does not have that shape is itself refused and is reported without the value: on import by table and stream line, on export by table and its ordinal in key order, an ordinal that holds only inside the export's one read transaction, so the operator finds the row by querying the table for ids that are not UUIDs, never by the ordinal. Every carried table that holds a JSON column is keyed that way today (entities, notes and events by their id, graph_edges by its id, which is unique on its own); the tables keyed by caller-chosen strings (entity_keys, entity_aliases, attachments) hold no JSON column. A pack that declares a table holding a JSON column names such an id column in the declaration, or the declaration is refused when the pack registers. The list is the command's own output to the operator and is never written to a log. The export check can be run on its own; it reads the source, writes nothing and prints the same list. A SQLite to SQLite move keeps U+0000, since SQLite stores and reads the JSON text unchanged and never converts it to `jsonb`, and refuses the others. Nothing is fixed up or skipped. The row stays readable on the source, and the correction is a repair on the source followed by a new transfer. This point covers the backend transfer of this amendment only; other import paths keep their own rules.

Tests: a store with one row in every declared pack table, two vector models and an attachment round-trips from SQLite to Postgres and back with equal parity reports; an undeclared table, a declaration without a namespace field, a missing blob and a dimension clash each refuse before the first write; `vectors = omit` reports its counts; two vectors swapped between subjects change the parity report; two stores that differ only in a model's metric give different parity reports; an export to an existing path, to a symbolic link, or to a destination replaced by a symbolic link just before the create refuses before the first line; after import, an ordinary insert succeeds on every carried table with an identity column; a search on a store with the pending-rebuild row refuses by name; a stream exported from SQLite by the same build imports into Postgres, and one whose recorded versions are not the importing build's for its dialect refuses before the first write; an export whose source takes a write between the census and the last table read produces the stream of the state at the census; one source holding each refused shape fails before the first write and names every offending row; each entry carries only the table, id, field and rule, so a refused graph_edges row shows its id and not its namespace, and no entry, log line or error carries the offending value; a pack declaration of a table with a JSON column and no UUID id column is refused at registration; an import line whose id field holds a caller-chosen string that is not a UUID in that form is refused, and neither the list, a log line nor an error carries that string, and an export of a source row whose id is such a string refuses it the same way; an import line whose caller-chosen id is a UUID in that form is listed by that id like a generated one; the same source with those rows repaired moves with equal parity reports; 1, 1.0, 1e0 and -0 keep their kind; U+0000 moves SQLite to SQLite and is refused toward Postgres; the check-only export run prints the same list and writes nothing.

## Amendment 4 (2026-12-13): tenant names, the login role and the tenant roles

- **Status:** Accepted 2026-12-13 (#7920)

Amendment 1 requires that a tenant's role holds privileges on its own schema and on nothing else, through role membership and default privileges included. It leaves the rules that make this hold (the login role, how a transaction takes the tenant role and how tenant roles are named), with their tests, to a later amendment, which it numbers 3. That number went to the transfer amendment, so this amendment carries those rules. Until it is accepted, Amendment 1's limit of one tenant per database stands.

1. **Names.** On a Postgres-backed store a tenant id is at most 53 bytes, and a longer id is refused before any statement runs. The schema is `tenant_` followed by the id, so it is at most 60 bytes, and it is always written quoted. An id holding a NUL or a double quote is refused, never escaped. The read-write role is named as the schema. The read-only role is `ro_tenant_` followed by the id, so it is at most 63 bytes, Postgres's identifier limit, and the server never truncates a name. The two role families have disjoint fixed prefixes and no name is rewritten into another form, so two ids never share a schema or a role. Roles belong to the cluster while a schema belongs to one database, so a tenant id lives in at most one database of a cluster (point 5). This replaces the schema name rule in Amendment 1's tenant id item: the `tenant_` prefix keeps every tenant schema out of `pg_`. A host that today names a tenant schema by the bare id moves to this rule before it binds a second tenant in one database.

2. **The tenant roles.** Both tenant roles are `NOLOGIN` and are members of no other role. The read-write role owns its schema and every object in it, so pack migrations and writes run as that role, and it holds nothing outside its schema. The read-only role holds `USAGE` on the schema and `SELECT` on its tables and sequences, including those later migrations create, through the default privileges the read-write role sets, and nothing else. Neither role holds a privilege on another tenant's schema.

3. **One login role.** The service connects as one login role per database. It is `NOINHERIT`, it is not a superuser, and it has none of `CREATEDB`, `CREATEROLE`, `REPLICATION` or `BYPASSRLS`. It owns no object and holds no privilege of its own on any tenant schema. It is a member of each tenant role it serves, so it reaches a tenant only by taking that tenant's role. `NOINHERIT` sets only the default for new memberships, so each membership of the login role in a tenant role is granted `WITH INHERIT FALSE, SET TRUE, ADMIN FALSE`, and the login role inherits no tenant privilege through any other membership. These grant options need PostgreSQL 16 or later.

4. **A transaction takes the tenant role.** Every transaction on a tenant's store runs `SET LOCAL ROLE` to that tenant's read-write role, or to its read-only role on a read-only binding, before its first statement and beside the existing `SET LOCAL search_path = pg_catalog`. `SET LOCAL` ends with the transaction, so the transaction-mode pooler of R5 stays valid and no connection carries a tenant from one checkout to the next. A read-only binding never takes the read-write role. A tenant store runs no statement outside such a transaction. This bounds a fault in the service, such as a statement aimed at the wrong schema, and not SQL a caller writes: the login role is a member of every tenant role, so a statement on its session could take another tenant's role, and `SET LOCAL` does not prevent that. No text a caller supplies is executed as SQL on a tenant connection: every statement is the build's own, and caller values, the literals of a graph query included, are bound as parameters. A deployment that must hold against SQL a caller writes needs a login role per tenant.

5. **Checked when a tenant is made.** Tenant creation refuses, naming the role, when either tenant role name already exists in the cluster, before any grant. It then reads the catalogs and refuses, naming the property, when a tenant role is a member of another role or holds a privilege outside its schema, when the read-write role does not own the schema, when the login role holds a privilege of its own on a tenant schema, or when a membership of the login role in a tenant role carries options other than those of point 3 or the login role inherits a tenant privilege through another membership. The existing grant report reads the same properties, membership options included, on demand. An ordinary open runs no extra query, as R5 requires. The login role cannot create a tenant, since it has no `CREATEROLE` and owns nothing: tenant creation runs under a separate provisioning credential that the service does not hold while serving, and that step creates the schema and both roles and grants the login role its membership in them. The credential itself is an operator matter outside this record.

Tests, on a live server with two tenants in one database: neither tenant's roles can read, write, alter or drop the other's schema, tables or sequences; the login role reads nothing in either schema without taking a role; a read-only binding's transactions run as the read-only role and every write refuses; after a transaction returns its connection to the pool, the next checkout runs as the login role. A 53-byte id creates its schema and both roles; a 54-byte id, a NUL and a double quote each refuse before any statement. Ids `alpha` and `alpha_ro` in one database give four distinct role names. A tenant whose role name already exists in the cluster, made from another database, refuses before any grant. Each property of point 5, broken in turn, refuses tenant creation by name; one arm changes a login role membership to `INHERIT TRUE`.

Alternatives considered:

- A login role per tenant. It would stop a session from taking another tenant's role. Rejected: it needs a credential and a pooler pool per tenant, and since no SQL a caller writes runs on a tenant connection (point 4), the per-transaction role covers the faults this amendment guards against.
- `SET ROLE` once per session. Rejected: a transaction-mode pooler hands a session to the next tenant's transaction.
- Shared tables with row-level security. Rejected by Amendment 1, which makes a tenant one schema.

## Amendment 6 (2026-12-13): a bound link commits its edge and its event together

- **Status:** Accepted 2026-12-13 (#7942)
- **Issue:** [#7830](https://github.com/ohdearquant/khive/issues/7830)

On a runtime bound to a Postgres project, `link` writes the edge through the bound graph store and then appends the link event through the bound event store as a second write (`link_on_bound_stores` in [`link_ops.rs`](../../crates/khive-runtime/src/operations/link_ops.rs)). When the append fails, the edge stays with no event and the call returns an internal error that names the edge. The unbound path writes the edge and its event in one transaction. A Postgres project holds its graph and event tables in one schema of one database, and `PgWriteUnit` ([`write_unit.rs`](../../crates/khive-db-postgres/src/write_unit.rs)) already holds one transaction in which `GraphStore` and `EventStore` calls commit or roll back together, so the same guarantee is available there. This amendment gives it to `link`, states the outcomes a caller sees, and orders the other bound writes that append their event separately. It is written in the types the crates hold today.

1. **One transaction for `link`.** On a Postgres binding, `link` runs in one `PgWriteUnit` on the project's stores. Inside it, the observed guarded upsert runs on the unit's own connection with the endpoint guard on: `observed_edge_upsert_in_tx` with the existing `EdgeUpsertRequest`, giving the existing `GuardedEdgeUpsertOutcome`. A refusal appends no event. A written outcome's disposition, surviving edge and preimage go to the existing link event builder, and the attributed event is appended on the same connection before `COMMIT`, with the actor, record namespace and endpoint kinds it carries today. An unconditional upsert, a second checkout, a nested transaction or a repair after the fact does not meet this point.

2. **How the runtime reaches it.** The runtime holds a binding as `CoreStores` and names no engine. `CoreStores` gains one provided method that takes a namespace, an `EdgeUpsertRequest` and a synchronous builder from the written result to its event, and runs the upsert and the append in one transaction. Its default reports that the stores cannot run the two writes in one transaction, and the runtime then keeps its current path for that binding. The Postgres stores implement it with a `PgWriteUnit`, whose `GraphStore` implementation gains `upsert_edge_guarded_observed`; today that call falls to the trait default, which refuses as unsupported. The builder does no I/O, so the unit awaits only its own statements, as _The atomic unit on Postgres_ requires.

3. **Outcomes.**

| Outcome                                                                                        | What the caller sees                                                                                                                                                                                |
| ---------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Refused before the transaction: a read-only binding, or a writer claim that is missing or lost | The typed refusal of today. No statement runs and no event is written.                                                                                                                              |
| The upsert refuses (`EdgeUpsertRefusal::MissingEndpoints` or `ResurrectionRequired`)           | The refusal outcome of today. The transaction rolls back, with no edge change and no event.                                                                                                         |
| The upsert or the append fails                                                                 | The error, after rollback. No new edge or event row survives and a prior edge is unchanged. The message no longer says that the edge persists.                                                      |
| The server answers `COMMIT` with an `ERROR` reply whose code is in the rollback set            | The same as a failed statement: a confirmed rollback. The set is class `23`, `40001` and `40P01`; no other reply confirms a rollback.                                                               |
| `COMMIT` was sent and no reply came, or the reply is another `ERROR`, `FATAL` or `PANIC`       | `StorageError::WriteOutcomeUnknown` with a redacted cause. The call does not claim a rollback and does not send the write again. Cleaning up the connection afterwards does not settle the outcome. |
| Confirmed commit                                                                               | The outcome of today, with the edge and its event both durable.                                                                                                                                     |

`PgWriteUnit::commit` today returns a driver error for every failed `COMMIT`. It is changed to tell the two `COMMIT` rows apart by the reply. An `ERROR` reply confirms a rollback only when its SQLSTATE is in one named set, each raised by a check the server runs before it writes the commit record: class `23` (integrity constraint violation, which covers a deferred constraint checked at commit), `40001` (serialization failure) and `40P01` (deadlock detected). Every other `ERROR`, and every `FATAL` or `PANIC` reply, leaves the outcome unknown, like a missing reply. A `FATAL` or `PANIC` reply can come after the commit record is durable, for example when the backend is terminated while it waits for synchronous replication; for the codes outside the set, an unknown outcome is safe whichever way the server behaves. The caller reads the outcome back before writing again.

4. **SQLite.** A SQLite binding, whose graph and event stores may sit in separate files, keeps today's behaviour, and nothing here claims atomicity across files. The unbound path is unchanged.

5. **The other bound writes.** These runtime writes also append their event in a separate call after the record write, through the bound event store on a Postgres binding: `update_edge` and `delete_edge` in `edge_query.rs`; the create event of an entity (`record_created_entity_event`) and of a claimed entity (`ensure_claimed_entity_create_event`) in `entity_create.rs`; the delete events of a note and of an entity (`delete_note_with_post_commit_report`, `cleanup_deleted_entity_indexes_and_event`) in `delete_restore.rs`. Each is connected to the rule of point 1 in its own change, with its own fault test, or that change records why its record and its event cannot commit together. The entity create and the two delete events are reported today as degradations after commit; a change that connects one of them says how that report changes. `link` comes first.

Tests, on a live server, both directly and through a transaction-mode pooler, on a non-default schema: a create, a live replacement and a resurrection each commit one edge and one event of the matching kind, with the disposition and preimage of today; a missing endpoint and a tombstone without `resurrect` each leave the graph unchanged and write no event; an append that fails by injection leaves no new edge row, and a replaced edge keeps its prior row, both read from a fresh connection; a `COMMIT` the server rejects with an `ERROR` whose code is in the set, one test per entry, reports that refusal and leaves neither row; a `COMMIT` rejected with an `ERROR` outside the set returns `StorageError::WriteOutcomeUnknown` and leaves neither row; a `COMMIT` that sends a `WARNING` notice and then succeeds commits the edge and its event; a `FATAL` reply to a `COMMIT` the server carried out returns `StorageError::WriteOutcomeUnknown`, and a fresh connection finds the edge and its event; a connection cut after `COMMIT` is sent returns `StorageError::WriteOutcomeUnknown` with no second write, and, run once where the commit landed and once where it did not, a fresh connection finds the edge and its event together or neither, never one without the other; a read-only binding and a lost writer claim refuse before any statement; a second tenant in the same database holding the same record ids sees no change; the `khive-storage` graph and event trait suites and the existing SQLite `link` tests pass unchanged.

Alternatives considered:

- Handing the engine's write unit to the runtime. Rejected: the runtime holds a binding as `CoreStores` and names no engine, and one provided method keeps it that way.
- Appending the event first. Rejected: the event carries the disposition and preimage that only the upsert knows.
- A repair that appends missing events later. Rejected: between the write and the repair an edge exists with no event, which this amendment exists to prevent.
