# ADR-028: Pack-Scoped Backends and Per-Pack Schema Declaration

**Status**: accepted\
**Date**: 2026-05-23\
**Authors**: khive maintainers

## Context

ADR-009 establishes that v1's multi-backend story is multiple SQLite files in one
process, with pack-scoped backend assignment and cross-backend routing handled by the
SubstrateCoordinator (ADR-029). ADR-017 establishes packs as the unit of vocabulary +
verb-handler composition. This ADR specifies (a) how packs declare their backend
assignment, (b) how each pack declares its schema additions, and (c) how the boot path
instantiates backends, applies schemas, and constructs packs.

### Different storage profiles

A research KG runtime has packs with materially different storage profiles:

| Pack                                      | Profile         | Reason                                                                           |
| ----------------------------------------- | --------------- | -------------------------------------------------------------------------------- |
| `kg`, `gtd`, `memory`, `comm`, `schedule` | Hot, shared     | Cross-pack linking is common (`task → entity`, `memory → entity`)                |
| `lore`                                    | Cold, dedicated | Large corpus (100K+ atoms); rare cross-link to hot data; separate VACUUM cadence |
| `archive`                                 | Read-only       | Frozen historical KG; never written; separate backup cadence                     |

These cannot be served by a single SQLite file without giving up:

- **Separate VACUUM schedules** — running VACUUM on a 100K-atom corpus blocks hot reads
- **Per-domain failure isolation** — corruption in the cold corpus should not corrupt the
  hot KG
- **Independent backup granularity** — `sqlite3 .backup` per file, not per logical slice
- **Per-tier query planner stats** — mixing hot + cold workloads poisons the SQLite
  optimizer's stats

The architecture must satisfy:

1. **Operator-declared backends.** Each backend is a named SQLite file with per-backend
   tuning (cache size, journal mode, read-only). The set of backends is explicit, not
   inferred.
2. **Pack-to-backend is 1:1.** Each pack instance is assigned exactly one backend.
   Multi-tier topologies are modeled as multiple pack instances.
3. **Cross-pack composition on shared backends.** Two packs assigned to the same backend
   compose directly (kg-entity links to memory-note works because they share tables).
4. **Per-pack schema isolation.** Each pack ships its own migrations; collisions on
   shared backends are caught at boot, not at first SQL error.
5. **Per-pack runtime instances.** Each pack receives a `KhiveRuntime` constructed over
   its assigned backend. The runtime sees one backend; the coordinator handles the rest.

## Decision

ADR-028 remains the accepted target design for pack-scoped backends, but the shipped
v1 configuration/runtime surface is narrower:

1. `KhiveConfig` currently parses only `[[engines]]` and `[actor]`.
2. Runtime boot constructs a single `KhiveRuntime` over one default backend.
3. Pack selection is global per ADR-027, not configured per `[packs.<name>]`.
4. `[[backends]]`, `[packs.<name>] backend = ...`, per-pack engine lists, declaration-order
   schema application, and per-pack runtime instances are deferred.
5. Unknown TOML keys are currently ignored by the parser; unsupported backend/pack keys do
   not configure runtime behavior.

The remaining multi-backend sections in this ADR describe the deferred target design unless
explicitly marked as shipped.

### 1. Current shipped configuration schema

The shipped config file is `khive.toml` or `.khive/config.toml` resolved per ADR-035. The
accepted fields today are:

```toml
[[engines]]
name = "default"
model = "all-minilm-l6-v2"
default = true
fusion_weight = 1.0
dims = 384

[actor]
id = "local"
display_name = "Local khive"
```

The following target fields are **deferred** and are not part of the shipped parser:

- `[[backends]]`
- `[packs.<name>]`
- `[packs.<name>].backend`
- per-pack `[packs.<name>].engines`
- backend tuning fields such as `cache_mb`, `journal_mode`, `pragma_synchronous`, and
  `read_only`

Current backend behavior is one default backend, `BackendId::main()`, backed by
`RuntimeConfig::db_path` (`~/.khive/khive.db` by default). The `kkernel backend`
commands expose this single default backend shape while the multi-backend parser/boot path
is deferred.

### 2. Deferred target Rust types

```rust
// crates/khive-config/src/lib.rs  (or in khive-mcp for v1 interim)
#[derive(Debug, Deserialize)]
pub struct AppConfig {
    pub backends: Vec<BackendConfig>,
    pub engines:  Vec<EngineConfig>,
    pub packs:    HashMap<String, PackConfig>,
}

#[derive(Debug, Deserialize)]
pub struct BackendConfig {
    pub name: String,
    #[serde(default)]
    pub kind: BackendKind,
    pub path: Option<PathBuf>,             // ignored when kind = Memory
    #[serde(default)]
    pub cache_mb: Option<usize>,
    #[serde(default = "default_journal_mode")]
    pub journal_mode: String,
    #[serde(default)]
    pub read_only: bool,
}

/// Backend kinds — enum so adding non-SQLite stores does not break the config schema.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackendKind {
    /// On-disk SQLite (default).
    #[default]
    Sqlite,
    /// In-memory SQLite — for tests and ephemeral deployments.
    Memory,
    // Future kinds (RocksDB, lmdb, custom) extend behind feature flags.
}

#[derive(Debug, Deserialize)]
pub struct PackConfig {
    /// Exactly one backend. References [[backends.name]].
    pub backend: String,
    /// References [[engines.name]]. Empty = no embeddings (CRUD-only pack).
    #[serde(default)]
    pub engines: Vec<String>,
}
```

### 3. `KhiveRuntime` accepts an instantiated backend

```rust
// crates/khive-runtime/src/runtime.rs
pub struct KhiveRuntime {
    backend:   Arc<StorageBackend>,
    embedders: Arc<EmbedderRegistry>,   // per ADR-031, filtered per pack
}

impl KhiveRuntime {
    /// Boot path constructs the backend + registry; runtime wraps them.
    pub fn from_backend(
        backend:   Arc<StorageBackend>,
        embedders: Arc<EmbedderRegistry>,
    ) -> Self;

    /// In-memory backend for tests. Default empty engine registry.
    pub fn memory() -> Result<Self, RuntimeError>;

    /// Access the underlying backend (e.g., to apply schemas during init).
    pub fn backend(&self) -> &StorageBackend;
}
```

`RuntimeConfig` shrinks — the data_path and embedding model move out (per ADR-031). What
remains is per-runtime tuning if any.

### 4. Pack-to-backend is 1:1

Each declared pack instance is assigned **exactly one** backend. Multi-tier topologies
(e.g., hot + cold memory) are modeled as multiple pack instances:

```toml
[packs.memory-hot]
backend = "main"
engines = ["bge-small-en-v1.5"]

[packs.memory-cold]
backend = "archive"
engines = ["bge-small-en-v1.5"]
```

Each pack instance gets one `KhiveRuntime` from its assigned backend. Routing within a
pack (when to write to hot vs cold) is the pack's responsibility, not the backend config's
— and is typically done by deploying two separate packs, not by complicating one. This
keeps "which backend did this write land on?" a config-visible question, not a pack-
internal one.

### 5. Per-pack schema declaration

`Pack` trait gains `schema_plan()`:

```rust
pub trait Pack: Send + Sync {
    fn name(&self) -> &str;
    fn version(&self) -> &str;

    /// Schema plan for this pack's substrate extensions.
    /// None = pure compute (no DB tables beyond shared substrate).
    fn schema_plan(&self) -> Option<&ServiceSchemaPlan>;

    // ... existing trait methods unchanged (ADR-017)
}
```

`ServiceSchemaPlan` already exists in `khive-db::migrations` per ADR-015. Each pack's plan
is applied to its assigned backend at boot, idempotently, with per-pack version tracking
via the `_schema_versions` table (one row per pack-versioned migration, keyed by
`(service, migration_id)`). This is a distinct ledger from the core `_schema_migrations` table
that ADR-015's base V1-VN migration pipeline uses (keyed by `version`); the two track two separate
migration mechanisms, and `_schema_versions` is the table the shipped `apply_schema_plan` runner in
`khive-db::migrations` reads and writes. (An earlier revision of this ADR named `_schema_migrations`
here; that was a documentation error against the implementation.)

The substrate / pack-extension boundary:

- **Substrate** (in `khive-db` base migrations): anything inherent to a substrate kind —
  `entities`, `notes`, `events`, `graph_edges`, `vec_*`, `fts_*`.
- **Pack extension** (in the pack's `schema_plan`): anything pack-specific —
  `memory_salience` columns, `task_due_dates`, `brain_posteriors`.

A pack only declares additional tables it needs beyond the substrate. The shared substrate
tables are owned by the substrate layer, not by packs.

### 6. Table naming convention to avoid collisions

When two packs share a backend, their schema plans apply to the same SQLite file. To
avoid collisions:

- **Pack-specific tables**: prefixed with the pack name. e.g., `kg_entity_extensions`,
  `gtd_task_dependencies`, `memory_salience`, `brain_posteriors`.
- **Shared substrate tables** (`entities`, `notes`, `events`, `graph_edges`, `vec_*`,
  `fts_*`): owned by `khive-db` base migrations; packs do not declare or modify them.

The prefix convention is binding for all packs. A pack author who declares a non-prefixed
table commits to substrate-level semantics and must coordinate that change via ADR.

### 7. Schema applied in TOML declaration order

For two packs sharing a backend, their schema plans apply in **TOML declaration order**.
Collisions on table names = boot failure with explicit error naming both packs and the
conflicting table.

```toml
# This order is also the schema-apply order on the shared backend.
[packs.kg]     = { backend = "main", ... }    # kg's plan applies first
[packs.gtd]    = { backend = "main", ... }    # then gtd's plan
[packs.memory] = { backend = "main", ... }    # then memory's plan
[packs.lore]   = { backend = "lore", ... }    # separate backend; independent order
```

Collision policy:

```
SchemaCollision { backend: "main", table: "tasks", packs: ["gtd", "tasktracker"] }
```

The error names both packs and the conflicting table. Boot does not proceed; the operator
must either rename one pack's table (by editing the pack) or move one pack to a different
backend. **Auto-prefixing** (silently renaming `tasks` → `gtd_tasks`) is rejected: it
hides bugs where two packs unintentionally claim the same logical table.

### 8. Deferred target boot sequence

```rust
// crates/kkernel/src/main.rs (kkernel boot)
fn main() -> Result<(), ServerError> {
    let cfg = AppConfig::load(&config_path)?;

    // 1. Construct named backends. Deduped by canonical path.
    let backends: HashMap<String, Arc<StorageBackend>> =
        instantiate_backends(&cfg.backends)?;

    // 2. Construct engine registry. Process-wide; one set of loaded models.
    let all_engines = Arc::new(EmbedderRegistry::from_config(cfg.engines)?);

    // 3. Discover available packs via inventory (ADR-027).
    let registry = PackRegistry::discover();

    // 4. For each declared pack: pick backend, filter engines, apply schema,
    //    construct pack with a fresh KhiveRuntime.
    let mut verb_builder = VerbRegistryBuilder::new();
    for (pack_name, pack_cfg) in &cfg.packs {
        let backend = backends.get(&pack_cfg.backend)
            .ok_or_else(|| ServerError::UnknownBackend(pack_cfg.backend.clone()))?
            .clone();
        let engines = all_engines.filter(&pack_cfg.engines);
        let runtime = KhiveRuntime::from_backend(backend.clone(), engines);

        let pack: Box<dyn PackRuntime> = registry.construct(pack_name, runtime)?;

        // Apply per-pack schema. Idempotent, version-tracked, collision-checked.
        if let Some(plan) = pack.schema_plan() {
            apply_schema_with_collision_check(&backend, pack_name, plan)?;
        }

        verb_builder.register(pack);
    }

    server::serve(verb_builder.build()).await
}

fn instantiate_backends(
    configs: &[BackendConfig],
) -> Result<HashMap<String, Arc<StorageBackend>>, ServerError> {
    // Dedup by canonical path — two declarations of the same path collapse to one Arc.
    let mut by_path: HashMap<PathBuf, Arc<StorageBackend>> = HashMap::new();
    let mut by_name: HashMap<String, Arc<StorageBackend>> = HashMap::new();
    for cfg in configs {
        let canonical = cfg.path.as_ref()
            .and_then(|p| p.canonicalize().ok())
            .unwrap_or_else(|| cfg.path.clone().unwrap_or_default());
        let backend = by_path.entry(canonical).or_insert_with(|| {
            Arc::new(open_backend(cfg).expect("open backend"))
        }).clone();
        by_name.insert(cfg.name.clone(), backend);
    }
    Ok(by_name)
}
```

### 9. Cross-pack composition

- **Same backend**: two packs share substrate tables; cross-pack linking is a direct
  edge insert. No coordinator involvement. This is the common case for hot packs.
- **Different backends**: cross-pack operations route through SubstrateCoordinator
  (ADR-029). The coordinator owns cross-backend edges, fan-out search, and partition
  tolerance. Amendment A5 adds a narrower registry-owned path for entity/note
  handle reads; it does not introduce general cross-backend mutation routing.

For a deployment that declares one backend with all packs assigned to it (the default
shape), the coordinator degenerates to a thin pass-through. Multi-backend complexity is
opt-in via TOML.

## Rationale

### Why TOML config, not code-level pack/backend pairing

Pack authors do not know the deployment shape. An operator who wants to put `lore` on a
separate file should not have to recompile or fork the lore pack. The TOML assignment is
the right place for this decision — pack authors define vocabulary; operators define
topology.

### Why 1:1, not 1:N pack-to-backend

1:N would push routing-within-pack semantics into the pack code (when does a write go to
hot vs cold?). Operators can configure this better than pack authors can guess. Splitting
into separate packs makes the assignment explicit and observable.

### Why `BackendKind` enum, not string

oxigraph's `StorageKind { RocksDb, Memory }` adopted as the precedent. An enum adds ~5
LOC and prevents a breaking config-schema change when the second kind arrives. Default
`Sqlite` means existing TOML files without `kind` continue to work.

### Why declaration order, not topological sort, for schema application

Declaration order is operator-controlled and operator-readable. Topological sort would
require packs to declare schema-level dependencies (orthogonal to `Pack::REQUIRES`, which
is vocabulary-level). A pack author who needs to run after another pack documents this in
their pack README; operators place the entries accordingly. Cheap and predictable.

### Why deduplication by canonical path

Two TOML declarations pointing to the same file should not open the file twice. Canonical
path dedup catches `~/.khive/khive.db` and `/home/user/.khive/khive.db` as the same
backend, producing one `Arc<StorageBackend>` shared by both names.

### Why collision is a boot error, not auto-prefix

Auto-prefixing silently renames tables and hides the conflict. Pack authors who declared
the same logical table by mistake need to fix it; pack authors who genuinely meant the
same table (an extension/subclass relationship) need a separate ADR. The collision error
catches both cases at boot, immediately.

## Alternatives Considered

### A. Single backend with namespace-only isolation

Keep one SQLite file; use the existing `namespace` field on every row. Pros: simplest
mental model. Cons: cannot isolate VACUUM, cannot read-only one slice, cannot backup
independently, hot/cold data interleave on disk. The lore pack's backend design explicitly
rejected this for these reasons.

Rejected. Namespace is for tenancy; backend is for storage profile.

### B. Backend registry inside `KhiveRuntime`

Runtime holds `HashMap<String, Arc<StorageBackend>>`. Verb dispatch picks a backend by
name. Pros: one runtime instance. Cons: pushes routing into runtime; packs would need to
know backend names; verb dispatch grows a routing concern. Rejected — routing belongs in
the configuration + coordinator layer.

### C. Multiple daemon processes, one per backend

Spin up one `kkernel` per backend. Pros: zero shared state. Cons: loses in-process cross-
pack composition; doubles operational surface; per-process MCP client connections
multiply. Rejected for v1 — process isolation is a future scale-out option.

### D. Pack declares backend in code, not config

Each pack hardcodes its backend name (e.g., `LorePack::BACKEND_NAME = "lore"`). Pros:
pack authors can't be misconfigured. Cons: removes the operator's flexibility; users who
want lore on the main backend (small deployments) lose that choice. Rejected.

### E. Topological sort by `Pack::REQUIRES` for schema order

Reuse the same dependency graph used for vocabulary loading (ADR-027). Pros: one ordering
rule. Cons: vocabulary dependencies and schema dependencies are different concerns. A pack
may consume another pack's vocabulary without needing its tables created first. Declaration
order is the right knob for schemas.

Rejected for schema ordering; `REQUIRES` is for vocabulary only.

### F. Auto-prefix on schema collision

Pros: never blocks boot. Cons: hides bugs (two packs that meant different things end up
sharing the renamed table, or two packs that meant the same thing end up with two parallel
tables). The collision detection forces the operator to resolve the conflict explicitly.

Rejected.

## Consequences

### Positive

- **Multi-backend** — main + lore + archive + arbitrary additional backends in one daemon
  process.
- **Per-backend tuning** — cache size, WAL pragma, read-only set per backend.
- **Cold/hot separation** — corpus on its own file with its own VACUUM schedule.
- **Per-domain failure isolation** — corruption in `lore.db` does not corrupt `main.db`.
- **Per-pack schema isolation** — each pack ships its own migrations; no schema crowding
  in `khive-db`.
- **Composable** — packs sharing a backend link directly; packs on separate backends
  compose through the coordinator (ADR-029).
- **Self-contained packs** — every pack declares (a) backend, (b) engines, (c) schema —
  one place to read what a pack needs operationally.
- **Backup granularity** — one SQLite file per backend; `sqlite3 .backup` per file.

### Negative

- **TOML configuration burden** — new mandatory `khive.toml` with backends + packs
  sections. Mitigation: built-in default config when file missing produces single-backend
  single-engine current behavior.
- **Cross-backend operations are non-atomic** — covered in ADR-029. Documented per-
  operation.
- **Schema collision potential** — two packs sharing a backend that declare the same
  table = boot failure. Mitigated by pack-name prefix convention and clear collision
  message.
- **Two-place editing for new packs** — code-level pack registration (ADR-027) AND
  config-level pack assignment. Mitigation: default config could include all known packs
  pointing at `main` so deployments that do not customize do not need to edit.

### Neutral

- **`khive-db` largely unchanged** — adds `sqlite_read_only` + `apply_pragma` helpers.
- **`khive-runtime` backend assembly is explicit** — `RuntimeConfig` remains a
  host-builder input, while an already-opened backend can be assembled only
  after schema and application-assisted cutover coordination. ADR-031 owns the
  embedder-registry evolution.
- **Verb dispatch unchanged** — verb→pack mapping resolved at pack construction.
- **MCP wire protocol unchanged** — clients see the same verbs; backend assignment is
  invisible.

## Migration

When `[[backends]]` is empty, the supported async single-backend host builder
opens the database selected by `RuntimeConfig::db_path` (defaulting to
`~/.khive/khive.db`), applies the ordinary schema prefix, and completes the
boot-gated V21 attachment cutover before exposing a runtime. With declared
backends, the async multi-backend builder inventories every distinct secondary
before coordinating V21 on canonical `main`.

The explicit schema-admin surface uses the same resolved topology without
constructing pack runtimes. `kkernel db migrate` and `kkernel db check` load an
explicit/discovered config; omitting `--backend` targets the configured set,
while `--backend <name>` selects a declared target. Migration deduplicates
physical aliases and advances distinct secondaries before `main`; a selected
`main` or physical alias retains those prerequisites. The admin configuration
clears packs and embedders, so it applies no pack-auxiliary DDL, while retaining
the blob configuration used only when authenticated legacy V20 moodboard
evidence requires hydration. Exact-current admin paths and migrations without
legacy moodboard model evidence do not resolve a BlobStore.
`db check` is the read-only projection of the same target plan: `main` or its
SQLite alias includes every secondary prerequisite; an independent secondary
remains a single target.
With no declared topology, the commands use implicit `main` at
`--db`/`KHIVE_DB` or the default path.
The pure planner rejects conflicting `read_only` declarations for any physical
SQLite alias before a selected migration can open a database. `--db :memory:`
instead makes every configured name a distinct ephemeral backend, so only the
literal `main` name retains the full prerequisite plan. Reported prerequisite
status follows physical backend identity; every alias of the selected main is a
target, not a prerequisite.
The Phase-4b V21 path remains subject to ADR-160's separately released Phase-4a
GC gate and mandatory fleet convergence/drain. Before cutover, Phase-4a
application-serving/read-write processes must also be quiesced or unable to
access the database; GC-only compatibility with completed V21 is not general
serving compatibility. The Phase-4b fleet starts only after the planned
topology validates exact-current.

`KhiveRuntime::new(RuntimeConfig)` remains a direct constructor for tests and
fresh/already-current single-backend databases; it refuses a legacy database
that needs application-assisted cutover. `from_backend` is a low-level assembly
seam for an already-prepared backend, not production migration or boot guidance;
fallible single-backend host assembly uses `from_prepared_backend` after
coordination.

ADR-029's `target_backend` column on `graph_edges` adds a nullable column with no data
churn for single-backend deployments.

## Open Questions

1. **`AppConfig` crate placement**. Two candidates: (a) `khive-mcp` directly (avoids new
   crate); (b) new `khive-config` crate (reusable from future binaries like a CLI tool).
   Default: (a) for v1, extract later if needed.

2. **Backend health checks at boot**. If a backend file is missing or corrupt, abort the
   whole daemon or skip that backend and load others? Default: abort with explicit error;
   partial boot is a footgun. Operators can comment out backends in TOML to skip.

3. **Pre-existing data migration**. Users with current single-backend deployment have
   data in `~/.khive/khive.db`. The default config keeps that file as `main`, so migration
   is automatic. If they later add lore to a separate file, existing lore-typed data in
   `khive.db` stays put; new lore writes go to `lore.db`. Document this clearly; provide
   a `kkernel migrate-backend` admin command for splitting if needed (future).

4. **Per-backend extension loading**. Different backends might want different SQLite
   extensions (sqlite-vec for vector-using backends, JSON1 for everywhere). Default v1:
   sqlite-vec loaded on every backend (cheap, idempotent). Per-backend extension lists are
   a future ADR if a real need emerges.

5. **Schema downgrade / pack removal**. If a pack is removed from `khive.toml`, its tables
   stay in place (no destructive cleanup). Future: a `kkernel db prune` admin command.
   Not v1 scope.

## References

- [ADR-009](ADR-009-backend-architecture.md) — multi-file SQLite federation; this ADR
  realizes the pack-scoped backend assignment.
- [ADR-015](ADR-015-schema-migrations.md) — `ServiceSchemaPlan` mechanism reused per pack.
- [ADR-017](ADR-017-pack-standard.md) — `Pack` trait gains `schema_plan()`.
- [ADR-027](ADR-027-dynamic-pack-loading.md) — `PackRegistry::discover()` provides
  available packs.
- [ADR-029](ADR-029-substrate-coordinator.md) — cross-backend operations atop the per-pack
  runtimes this ADR constructs.
- [ADR-031](ADR-031-multi-engine-retrieval.md) — `EmbedderRegistry::filter()` produces
  per-pack engine views.
- [ADR-035](ADR-035-cli-config-and-auto-embed.md) — project-vs-user TOML override
  resolution.
- [ADR-071](ADR-071-backend-pluggable-runtime.md) — `BackendHandle` seam (see Amendment A1 below).

## Amendment A1: `BackendHandle` replaces `Arc<StorageBackend>` (ADR-071, 2026-06-25)

ADR-028 §3 specifies `KhiveRuntime { backend: Arc<StorageBackend>, ... }` in its deferred
target Rust types. ADR-071 amends this: the field becomes `handle: BackendHandle`, where
`BackendHandle` is a struct of `Arc<dyn Trait>` handles defined in `khive-runtime`.

The amendment changes two items in ADR-028:

**§3 — `KhiveRuntime` accepts an instantiated backend**

The struct definition and constructor change from:

```rust
pub struct KhiveRuntime {
    backend:   Arc<StorageBackend>,
    embedders: Arc<EmbedderRegistry>,
}

impl KhiveRuntime {
    pub fn from_backend(backend: Arc<StorageBackend>, embedders: Arc<EmbedderRegistry>) -> Self;
    pub fn backend(&self) -> &StorageBackend;
}
```

To:

```rust
pub struct KhiveRuntime {
    handle:      BackendHandle,
    /// `None` when bound to main; `Some(main_handle)` for secondary backends.
    /// See ADR-073 for the core-backend accessor contract.
    core_handle: Option<BackendHandle>,
    embedders:   Arc<EmbedderRegistry>,
}

impl KhiveRuntime {
    /// Boot path constructs a BackendHandle from backend traits; runtime wraps it.
    pub fn from_handle(handle: BackendHandle, embedders: Arc<EmbedderRegistry>) -> Self;

    /// Convenience constructor for the shipped SQLite boot path.
    pub fn from_sqlite(backend: Arc<StorageBackend>, embedders: Arc<EmbedderRegistry>) -> Self;

    /// In-memory backend for tests.
    pub fn memory() -> Result<Self, RuntimeError>;

    /// Return a runtime handle bound to the main (shared-graph) backend. See ADR-073 §2.
    pub fn core(&self) -> KhiveRuntime;

    /// Wire this runtime as a secondary-backend runtime pointing at `main_handle`.
    /// Called by the boot path for non-main pack runtimes. See ADR-073 §3-4.
    pub fn with_core_handle(self, main_handle: BackendHandle) -> Self;
}
```

`KhiveRuntime::backend()` is removed. Code that accessed the backend directly accesses
specific capability handles through `BackendHandle` instead.

**§8 — Deferred target boot sequence**

The boot sequence constructs a `BackendHandle` per pack (via `BackendHandle::from_sqlite`
for the SQLite boot path) instead of an `Arc<StorageBackend>`. `KhiveRuntime::from_handle`
replaces `KhiveRuntime::from_backend` at the pack-instantiation step. For non-main packs,
`with_core_handle` wires the main backend accessor per ADR-073 §4:

```rust
let backend     = backends.get(&pack_cfg.backend)?.clone();
let handle      = BackendHandle::from_sqlite(backend);
let main_handle = BackendHandle::from_sqlite(main_backend.clone());
let runtime     = KhiveRuntime::from_handle(handle, engines);
let runtime     = if pack_cfg.backend != BackendId::MAIN {
    runtime.with_core_handle(main_handle)
} else {
    runtime
};
```

All other ADR-028 mechanics (TOML shape, 1:1 pack-to-backend assignment, schema collision
detection, declaration-order application, cross-pack composition) are unchanged.

## Amendment A2: Read-only backends are snapshot-inspection runtimes (2026-08-09)

ADR-028 names `archive` as a read-only storage profile but did not define a
write-free boot and request lifecycle. A runtime cannot claim read-only support
if opening a store, registering a configured embedding model, applying pack
schema, or appending the dispatch audit row still acquires the SQLite writer.

The SQLite implementation therefore treats a read-only backend as an existing
snapshot-inspection runtime. Read-only mode is selected either by an explicit
backend option or, for normal single-backend boot, by detecting that an existing
database file has no filesystem write bits. The pool opens every connection
with SQLite read-only flags and additionally applies `query_only` to its writer
slot.

Boot and access obey these rules:

1. The snapshot must already exist and its core migration ledger must be the
   exact contiguous canonical sequence through this build's latest migration.
   Matching only `MAX(version)` is insufficient: missing middle rows, foreign
   versions, renamed rows, behind ledgers, and ahead ledgers all fail without
   writes and with an actionable compatibility diagnostic. Validation checks
   out a reader before any writer acquisition. A file-backed read-only pool
   keeps at least one genuine read-only reader even when the snapshot uses a
   rollback journal rather than WAL; `reader()` never aliases that inspection
   onto the query-only writer slot. Persistent-WAL inspection also leaves the
   source files and directory unchanged. A clean checkpointed main file with no
   sidecars uses an encoded read-only `immutable=1` URI solely to prevent
   SQLite from creating fresh `-wal`/`-shm`. If committed frames remain, the
   frozen snapshot must include both `-wal` and a filesystem-read-only `-shm`;
   ordinary read-only WAL semantics then preserve frame visibility. A
   non-empty `-wal` without that index is rejected before open because
   immutable SQLite would omit the committed frames, and a writable `-shm` is
   rejected as potentially live. Rollback-journal databases never use
   immutable mode and retain SQLite change detection.
2. Boot does not register embedding models, apply pack-auxiliary schema, start a
   writer task, checkpoint, or schedule a WAL sweep for that backend. Daemon
   warm hooks remain per-pack-runtime aware: writer-bearing ANN warm and session
   mirroring are suppressed on a read-only assigned backend, and warm phase
   telemetry and lazy embedder-initialization telemetry perform no event append
   there. The schedule ticker is admitted
   only when the schedule pack's own assigned backend is writable; a read-only
   main does not disable a schedule pack routed to a writable secondary, nor
   does a writable main enable a read-only schedule secondary. Feature-enabled
   email and Telegram tasks apply the same per-runtime rule in addition to the
   daemon-role gate: inbound polling is admitted only when the runtime serving
   `comm.ingest`/heartbeat/cursor verbs is writable, while outbound delivery is
   admitted only when the runtime serving generic `list`/`update` can durably
   claim and mark delivery. The two decisions remain independent in a mixed
   topology, and neither adapter polls or sends before its decision passes.
   Filesystem blob-store construction is gated by the runtime assigned to the
   `blob` pack as well: a read-only blob runtime opens only an existing root,
   never materializes the default directory, and rejects put/delete/sweep
   mutators. A writable blob secondary beside a read-only main remains
   writable, while a read-only blob secondary beside a writable main does not.
3. Store acquisition does not run lazy DDL or repair DML. A requested optional
   vector, sparse, or text-search table must already exist in the snapshot and
   is checked through a reader connection, never the pool's query-only writer
   slot. An ANN cache miss does not enqueue registration, rebuild, checkpoint,
   or compaction work: memory recall uses its exact sqlite-vec reader fallback,
   while knowledge search retains its FTS and load-only fresh-tail paths.
4. Mutation semantics are unchanged: DDL and DML remain rejected by the SQLite
   open flags and `query_only`, regardless of verb metadata.
5. When the main audit backend is read-only, the registry deliberately omits the
   `EventStore` instead of attempting a known-failing append. Every successful
   non-help MCP operation carries an envelope-level advisory with stable code
   `audit_persistence_skipped_read_only`; the verb-owned `result` is unchanged.
   Error entries do not claim that an audit write was skipped.
6. The effective main-backend mode is part of the warm-daemon engine identity,
   and each declared backend's explicit `read_only` mode is part of the
   topology fingerprint. A chmod-detected single-backend snapshot therefore
   cannot forward through a daemon that retained a writable handle to the same
   path. Multi-backend configurations must declare `read_only = true`
   explicitly when a SQLite path has no write bits; boot rejects an undeclared
   mode change instead of fingerprinting it as writable.

This mode is for offline analysis of frozen snapshots. It provides neither a
durable dispatch audit trail nor durable accounting and says so on every
successful operation. Deployments that require ADR-103/ADR-133 audit durability
must use a writable audit backend. These constraints preserve ADR-028's physical
isolation and do not weaken any mutation path.

## Amendment A3: backend route validation and search runtime selection (2026-09-14)

**Status**: Proposed
**Issues**: #2590, #2591, #2598, #2600

Require `[[backends]]` / `[packs.<name>]` configuration to validate every
explicit pack route. When no backends are declared, `main` is the sole implicit
backend and the only accepted explicit route. Backend fields `cache_mb` and
`journal_mode` remain parsed but rejected until their behavior is implemented.

Backend `served_kinds` declarations constrain substrate search fan-out. An
omitted declaration conservatively serves every substrate; an explicit one must
be nonempty. Configured backends must collectively cover `note` and `entity`,
and the completed coordinator registry checks the same coverage over loaded
runtimes before serving. A declaration without a loaded runtime cannot provide
search coverage. Event-only secondaries remain valid when the other backends
cover both searchable substrates. Coverage errors identify the missing kinds
and the backend names considered.

The coordinator registers one search runtime per backend. Boot constructs pack
runtimes from the same base embedding configuration, with `no_embed` clearing
the default and additional models for that pack. For each backend, registration
prefers a runtime retaining configured models, then the lexicographically first
pack name as a stable tie-break. When all packs on a backend disable embeddings,
the backend remains text-only. This selection changes neither the pack runtime
used for writes nor its `no_embed` setting.

`main` is registered first when loaded; remaining backend IDs are registered in
lexicographic order. If no pack uses `main`, the first loaded backend in that
order is primary. Backend selection is independent of hash-map iteration order.
This preserves ADR-029's separation: each backend runtime owns its embedding
search and engine fusion; the coordinator fuses backend result lists.

Implementation acceptance must separately prove that the verbatim documented example validates; implicit-main routes reject unknown backends; explicit declarations and actual coordinator runtimes cover both searchable substrates; and mixed `no_embed` packs retain vector search without changing write opt-out. Existing invalid-field and empty-declaration guards remain. Default/extra-model and all-text-only controls accompany selection. The production coordinator-attached boot path is covered; APIs that construct a server without a coordinator do not gain a new fan-out claim from this amendment. Extra-model-only selection preserves configured models without changing the existing default-model vector-arm policy.

## Amendment A4: `[[backends]]` and `[packs.<name>]` are shipped, not deferred (2026-09-20)

**Status**: Accepted

Section 1 above lists `[[backends]]`, `[packs.<name>]` and `[packs.<name>].backend` as target
fields "not part of the shipped parser". That was true when the section was written and is no
longer true: the shipped parser reads both. `KhiveConfig.backends: Vec<BackendConfig>` and
`KhiveConfig.packs: HashMap<String, PackConfig>` are deserialized from the config file
(`crates/khive-runtime/src/engine_config.rs`, `KhiveConfig` with its `backends` and `packs`
fields, `BackendConfig`, and `PackConfig.backend` with its `no_embed` opt-out), and the serve
boot path constructs one pack runtime per assigned backend and applies each pack's schema plan
on that backend (`crates/khive-mcp/src/serve.rs`, the per-pack runtime map and `backend_for_pack`).
Amendments A2 and A3 already describe behavior that only exists because these fields are
parsed. A reader deciding where a new pack's data lives should read the config schema from
`engine_config.rs` and the examples in Sections 4 through 7, and treat the "deferred" list in
Section 1 as a record of the original plan. Of the tuning fields named there, `cache_mb` and `journal_mode` keep the A3 position (parsed, rejected at validation), `read_only` carries the A2 snapshot-inspection semantics, and `pragma_synchronous` is not parsed.

## Amendment A5: shared KG handle reads across pack backends (2026-09-22)

**Status**: Accepted

A KG entity or note returned from a configured secondary backend must remain
readable by `get` and eligible as a `brain.feedback` / `brain.auto_feedback`
target. These consumers share a read-only resolver held by `VerbRegistry`,
installed by `PackRegistry::register_packs_with_runtimes` from the default
runtime and configured pack runtimes, deduplicated by `BackendId`. Direct
registry dispatch and MCP dispatch use the same resolver; coordinator attachment
is not required for these handle reads. Ordinary single-runtime registration
retains its supplied runtime's local behavior.

The Rust seams are `resolve_kg_read_by_id(runtime, token, id, include_deleted)`
and `resolve_kg_read_prefix(runtime, token, prefix, include_deleted)`. Callers
provide the token already authorized by dispatch. UUID reads do not filter the
stored namespace, consistent with ADR-007. `get(include_deleted=true)` retains
its existing namespace ownership check for deleted records; feedback admits
only live entities and notes.

Prefix lookup combines distinct UUIDs across the configured backend inventory
and retains the existing entity/note/edge/event collision domain, including
sidecar events. Repeated sightings of the same UUID count once; different UUIDs
produce `AmbiguousPrefix`. A uniquely resolved UUID is not a substrate assertion:
the consumer still fetches and checks its target type. Backend failures propagate
even if another backend already has a match; a failure is not absence.

Only entity/note payload reads gain this routing. Name/key lookup, existing
edge/event and pack-private payload paths, `update`, `delete`, and other mutation
routes remain unchanged. Brain uses the resolver to read its target, while its
events, private event log, profiles and snapshots remain on its configured home
runtime. This creates no cross-database write transaction. Knowledge-private
atom/domain targets remain outside brain's KG target API and continue through
`knowledge.feedback`.

For example, with `comm` on a secondary backend and the search coordinator
configured to include it, copy a full UUID from `search(kind="message",
query="handoff")` into `get(id="<uuid>")` or
`brain.feedback(target_id="<uuid>", signal="useful")`. Search selection and
fan-out remain governed by ADR-029; this amendment makes the returned KG handle
usable by those consumers without changing the message's backend or namespace.

## Amendment A6: configuration types and boot path as built (2026-09-25)

**Status**: Accepted (2026-09-25)

**Context.** Section 2 specifies the target configuration types as `AppConfig`,
`BackendConfig`, `BackendKind` and `PackConfig` in `crates/khive-config/src/lib.rs` "(or in
khive-mcp for v1 interim)". Section 8 boots from `AppConfig::load` in
`crates/kkernel/src/main.rs`, and Open Question 1 asks which of those two crates should hold
`AppConfig`. Neither placement was built. The repository history has no `crates/khive-config`
path, and no type named `AppConfig` exists under `crates/`. Commit e1687e60b added the backend
and pack types to `crates/khive-runtime/src/engine_config.rs` as fields of the existing
top-level `KhiveConfig`:

- `KhiveConfig.backends: Vec<BackendConfig>` and `KhiveConfig.packs: HashMap<String, PackConfig>`
  sit beside `engines`, `actor`, `runtime` and the other sections of the same file.
- `BackendKind` matches Section 2: `Sqlite` (the default) and `Memory`.
- `BackendConfig` has `name`, `kind`, `path`, `cache_mb: Option<u32>`,
  `journal_mode: Option<String>`, `served_kinds` and `read_only`. `cache_mb` and
  `journal_mode` are parsed and then rejected at validation (Amendment A3), `served_kinds`
  is the declaration Amendment A3 describes, and `read_only` carries the Amendment A2
  semantics.
- `PackConfig` has `backend` and `no_embed`. It has no `engines` field, so the per-pack
  engine lists shown in Sections 2 and 4 configure nothing. The only per-pack embedding
  control is `no_embed`, whose effect on search runtime selection Amendment A3 describes.

The boot sequence that Section 8 sketches is implemented in `crates/khive-mcp/src/serve.rs`.
`build_server_inner` loads the file with `KhiveConfig::load_with_home_fallback_and_source`
and, when `[[backends]]` is declared, calls
`build_registry_for_multi_backend_with_db_anchor_and_max_readers`. Its inner
builder, `build_registry_for_multi_backend_inner_with_max_readers`, opens the declared
backends through `prepare_configured_storage_topology`, then iterates the selected pack
names. For each pack it resolves the backend with `resolve_pack_backend_config` and builds
one runtime with `build_pack_runtime`. It then applies every pack schema plan with
`VerbRegistry::apply_schema_plans_with_map`, which fails boot with `PackSchemaCollisionError`
(`crates/khive-runtime/src/pack.rs`) when two packs on one backend declare the same table.

Amendment A4 already records that `[[backends]]` and `[packs.<name>]` are shipped and sends
readers to `engine_config.rs`. It does not touch Sections 2 and 8 or Open Question 1, which
still name `AppConfig` at a path that has never existed.

**Decision (accepted).** Section 2's target types are realized as `KhiveConfig`,
`BackendConfig`, `BackendKind` and `PackConfig` in `crates/khive-runtime/src/engine_config.rs`.
`AppConfig` is no longer a target type, and this ADR plans no `khive-config` crate. Open
Question 1 is closed by that placement: the types live in `khive-runtime` with the rest of
the configuration schema, which is neither of the two candidates the question listed.
Section 8's code block stays as an outline of what boot does (open the declared backends,
build one runtime per pack, apply each pack's schema plan with the collision check, register
the verbs). The `serve.rs` functions named above are its implementation, and the order of
those steps inside them is not fixed by this amendment. The per-pack `engines` list is
unimplemented and deferred; until an amendment specifies it, a pack either uses the base
embedding configuration or sets `no_embed`.

**Alternatives considered.**

- Keep `AppConfig` as the target and move the fields into a new `khive-config` crate. This
  would split one configuration file across two schema types, or move the whole of
  `KhiveConfig` and its validation for no behavioural gain. The shipped type already
  carries every Section 2 field except the per-pack engine list.
- Accept `KhiveConfig` and also require the per-pack `engines` field now. That is a new
  runtime behaviour, a per-pack filtered embedder registry, and it needs its own
  specification of how a filtered pack interacts with Amendment A3's search runtime
  selection. It is not a documentation correction.

**Consequences.** Readers looking for Section 2's types go to `engine_config.rs`, and the
Section 8 pseudo-code is no longer read as a description of `kkernel` boot. The Section 4
examples that set `engines = [...]` under `[packs.<name>]` describe the deferred per-pack
engine list, not a working configuration. Sections 2, 4 and 8 keep their text as the
original plan.

**Refs.** #2270 (added `PackConfig.no_embed`); commit e1687e60b (added `BackendConfig`,
`BackendKind`, `PackConfig` and the `KhiveConfig` fields).

## Amendment A7: declared table rebuild for a changed check (2026-12-04)

**Status**: Proposed

**Context.** A pack's schema plan is idempotent DDL applied at every start. As built it is not
versioned: the runtime passes the plan's statements and its nullable-column additions to
`StorageBackend::apply_pack_ddl_statements_with_columns`, and nothing records which plan a store
last saw. Section 5 describes pack migrations recorded one row each in `_schema_versions`; pack
plans as built do not use that ledger. `CREATE TABLE IF NOT EXISTS` leaves an existing table alone, so a `CHECK` constraint is
fixed once a store has created its table, and SQLite cannot change a check in place. The
operation pack's record kinds are such a check: `operation_records.kind` lists the seven kinds of
0.25.0, and every store created before the next kind, `goal`, would refuse it.

**Decision.**

1. A pack declares a rebuild as `Pack::SCHEMA_TABLE_REPLACEMENTS: &[PackTableReplacement]`
   (`khive-types`), mirrored by `PackRuntime::schema_table_replacements` and generated by
   `pack_runtime_metadata!`. A declaration names `table`, `marker` (text found in the stored
   `CREATE TABLE` of `table` only in the new shape), `columns` (the new shape's column names in
   order), `rebuilds` (every table the script drops and recreates, `table` among them) and
   `script`.
2. `StorageBackend::apply_pack_schema(statements, additions, replacements)` runs one writer
   transaction, begun with `BEGIN IMMEDIATE` before any step: the column additions, then the
   plan's statements, then each declaration in order.
   - The stored table must exist. On a new store the plan's statements have just created it in
     the new shape.
   - The stored `CREATE TABLE` contains the marker: the table already has the new shape. Its
     columns must equal `columns`; otherwise the plan is refused (`pack table replacement of
     <table>: the stored table carries the marker ... it is not rebuilt again`). A table is never
     rebuilt twice.
   - No marker: every table in `rebuilds` is read whole, the script runs, and each table must
     then hold the same rows, compared value by value and sorted by every column.

   When any rebuild ran, the plan's statements run again and recreate the triggers and indexes
   that went with the dropped tables. Last, every declared table must carry its marker and its
   columns, and the column additions are validated as before.
3. Any failure rolls the whole transaction back: a busy store at `BEGIN IMMEDIATE`, a script
   error, a changed or missing row, a marker absent after the plan, a marker on a table with
   other columns. The store keeps the shape it had. `VerbRegistry::apply_schema_plans_with_map`
   then refuses boot with `PackSchemaCollisionError` naming the pack, its message carrying the
   cause (`DDL error: pack table replacement of <table>: ...`); the non-fatal
   `apply_schema_plans` logs the same error, as it does for any plan.
4. Section 7's collision check counts every table in `rebuilds` as claimed by the declaring
   pack, as it counts column additions.
5. A script creates each new table under another name exactly as the plan's statement creates
   it, copies the rows in key order, drops the referencing tables before the referenced ones,
   and renames each new table into place. It runs with the connection's own settings, foreign
   keys on and `legacy_alter_table` off, so a rename also rewrites the references other new
   tables hold to the renamed one. A rename re-reads the whole schema: a store holding a trigger
   or view that names a missing table refuses it, and the plan rolls back as in 3.
6. The rebuild reads every row of each rebuilt table into memory twice, once before and once
   after the script, and copies it once. Its boot cost grows with those tables.

**Backends.** Pack DDL, column additions and rebuilds run only on a writable `StorageBackend`,
which is SQLite for both shipped `BackendKind`s: `Sqlite`, and `Memory`, an in-memory SQLite
database. A read-only backend (Amendment A2) runs no plan and no rebuild and reads its snapshot
in the shape it has. No other kind of backend runs pack DDL. A script is SQLite SQL, so a
backend of another kind that comes to run pack DDL refuses to load a pack declaring a rebuild
until an amendment gives that backend its own form.

**First use.** `sql/003-operation-records.sql` of the operation pack adds `goal` to the kind
check. The pack declares table `operation_records`, marker `'goal'`, its ten columns, rebuilds
`operation_records` and `operation_record_actors` (whose rows reference it), and the script
`sql/replace-operation-records.sql`. No verb writes a goal record yet; the goal kind is its own
change.

**Two processes on one store.** `crates/khive-pack-operation/tests/schema_rebuild.rs` opens two
runtimes on one file, so two connection pools. The released one applies 0.25.0's operation
statements, which differ from this tree's `sql/` only in the kind check; both record through this
tree's verbs, whose record SQL is unchanged since 0.25.0.

- The 0.25.0 boot writes records and keeps its connections open while the new boot rebuilds.
  During the rebuild transaction its writes wait on the write lock and its reads see the old
  tables (SQLite's locking; the test does not run the two at the same instant).
- After the rebuild both boots read the same rows and the same frontiers as before, the triggers
  and index are the same, update and delete stay refused on both tables, and
  `foreign_key_check` is empty. The 0.25.0 boot appends to the rebuilt tables through its open
  connections, which prepare their statements again for the new schema, and each boot reads what
  the other wrote.
- Each starts again: the 0.25.0 statements are `IF NOT EXISTS` and change nothing, and the new
  boot finds the marker and rebuilds nothing; each table keeps its root page.
- A reader with no goal kind cannot read an operation holding a goal record. A frontier or check
  of that operation fails with an internal error naming the record payload
  (`operation <id>: record payload: ...`); every other operation keeps working. A 0.25.0 binary
  is such a reader, so it is not refused by name today. The goal-kind change starts from this.

**Alternatives considered.**

- Version pack plans through `ServiceSchemaPlan` and `_schema_versions` as Section 5 first
  described. Pack plans are not versioned as built; versioning all of them is a larger change
  than one declared rebuild, and a marker reads the table's own shape where a ledger can
  disagree with it.
- A table of its own for goal records, as ADR-222 A2.6 did for source orders. A goal is a record
  in the operation's dense sequence, with supersession and an actor row; a second table splits
  one sequence in two.
- Drop the kind check. It is the store's own refusal of a kind no verb defines, and every store
  would lose it for the sake of one change.
- Edit the stored check text with `PRAGMA writable_schema`. SQLite's documentation warns that
  misuse of that pragma easily corrupts the database file.

**Consequences.** Each store rebuilds the declared tables once, at the first boot of a binary
that declares the rebuild. A later change to the same table replaces the declaration with one
whose marker is text every earlier shape lacks and whose script copies from every earlier
shape, and the earlier declaration goes with it, so a store of any age goes to the newest shape
in one rebuild.
