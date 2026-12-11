# Code ontology design

The code pack extends the shared graph vocabulary for source structure and audit findings without
adding a private storage substrate or a new edge relation.

## Entity and note modeling

Modules, functions, datatypes, and interfaces are `concept` entities distinguished by governed
`entity_type`; the pack contributes no new base entity kind. A finding is an epistemic note attached
to a project or code concept, not an entity. Its `defect` alias and lifecycle transitions are
registered through the shared note-kind registry.

## Edge rules

Twenty-two additive endpoint rules use the existing `depends_on`, `contains`, `implements`, and
`extends` relations. They model code dependencies, project/module containment, implementation of
interfaces or concepts, and interface/datatype inheritance. Declaring base-covered containment and
extension rows here keeps pack introspection complete without changing the closed relation enum.

L1/L1.5 dependency edges retain ecosystem evidence in `metadata.dependency_kinds` and expose the
portable policy contract in `metadata.dependency_scopes` (`normal`, `dev`, or `build`). Module
imports default to `build`; project imports inherit a matching manifest declaration's scope and
otherwise default to `build`. An edge is dev-only only when its scope set is exactly `{dev}`.

L1.5 import edges are a **static lexical-coupling signal**, not a runtime import graph. The
coverage-floor scanner is regex-based and does not classify block or guard scope: it includes
Python imports under `if TYPE_CHECKING:`, function-local imports, and equivalently indented or
nested matches in the other supported languages. Consequently, a `depends_on` cycle derived from
L1.5 says that the source texts reference one another; it does not by itself establish a
module-initialization or runtime dependency cycle. The current edge metadata does not distinguish
these cases, so consumers needing runtime-cycle claims must confirm scope from source or wait for a
scope-aware scanner tier.

L2 reuses the closed edge vocabulary: modules `contains` their current declarations, symbols
`depends_on` other declarations for resolved path calls and supported type references, and
datatypes `implements` interfaces for positive trait implementations. L2-derived edges are limited
to one source project and language. Their metadata records the evidence class without introducing
new relation names, and `last_seen_at` distinguishes edges observed in the current project/language
sweep from retained history. File-backed modules keep the established flat project-owned scaffold;
inline modules and declarations are contained by their immediate module owner.

## Source and coverage provenance

Every L1.5 module carries `source_project`, repository-relative `source_path`, `source_revision`,
and `content_hash`. `source_revision` is the observed git `HEAD`, or `unversioned` outside a
committed repository; `content_hash` still describes the scanned working-tree bytes. Module UUIDs
remain the stable semantic identities from ADR-085 B4. Rust `src/lib.rs` and `src/main.rs` roots use
`crate` and `crate::main` module paths so both physical files remain independently addressable.

The opt-in L2 tier stores Rust declarations as ordinary `concept` entities. Functions use the
`function` subtype, structs/enums/unions/type aliases use `datatype`, traits use `interface`, and
inline modules use `module`. Symbol identity is deterministic across re-ingest and includes the
source project, language, containing module path, declaration name, and canonical subtype. Each
symbol copies `source_project`, `language`, `source_path`, and `source_revision` for direct audit,
while the owning module's matching `source_revision` and `declaration_ids` array are the
authoritative statement of which declarations are current. A successful scan of an empty source
file records `declaration_ids=[]`; a changed file that no longer parses loses its ownership stamp
without deleting its historical symbol rows. The module's `l2_content_hash` records the bytes that
produced that L2 ownership stamp independently of the shared `content_hash`, which L1.5 may refresh
earlier in a combined pass. Resolution and edge refresh use only declarations proven current by
the active L2 invocation, never ownership left ambient by a prior sweep.

Rust L2 extraction uses `syn::parse_file` with a visitor. It covers functions, structs, enums,
unions, type aliases, traits, inline modules, selected type references, and positive
`impl Trait for Type` relationships. Direct path calls represented by `ExprCall` form the deliberate
call-graph floor. Method dispatch, macros, function values, dynamic dispatch, and other semantic
Rust relationships are outside that floor, so L2 must not be interpreted as a complete call graph.

Before Rust L2 parsing, the scanner refuses non-regular files, source files over 2 MiB, and files
that exceed its conservative syntax-complexity limits. Each refusal increments
`symbol_parse_failures`, records a warning, and leaves no current declaration ownership stamp;
other files in the sweep continue. A size refusal uses a `refused:` module fingerprint rather than
claiming a full-content hash for bytes it did not read. L1 manifests and L1.5 sources share
the 2 MiB input ceiling. The reader verifies the opened regular file remains inside the canonical
ingest root, checks its length, and reads at most the ceiling plus one byte on that same descriptor.
An oversized manifest increments `manifest_files_refused`; an oversized L1.5 source increments
`source_files_refused`. Each refusal names the path and ceiling in `warnings`, and healthy siblings
continue. Recursive walks, manifest parsing, source reads, and import extraction run on blocking
workers; graph and FTS writes stay on the async ingest path. A parsed manifest index supplies
source ownership for the sweep, so files in one package do not reopen the same manifest.

`import_scan_status` distinguishes `scanned`, `partially_resolved`, and `unscanned` modules, with
`import_specifier_count` and `unresolved_import_count` recording the completed scan's coverage.
Both the project and module endpoints of `project contains module` carry the same
`source_project`, so either endpoint supports ownership aggregation.

## Map analysis

`code.coupling`, `code.health`, and `code.cycles` analyze one operator-registered map,
named by `map`, through the same read-only registry as the reads below. See [analysis parameters and results](api/analysis.md)
for degree ranking, coherent health snapshots, cyclic components and bounded responses.

## Registered map reads

`code.list(map, kind?, project_id?, cursor?, limit?)`,
`code.search(map, query, kind?, project_id?, cursor?, limit?)`, and
`code.deps(map, id, direction?, max_depth?, limit?)` read an operator-registered map
through the shared read-only registry. They accept a map name, never a filesystem
path; responses echo that name. Unknown maps and malformed parameters fail before
opening a database. See [ADR-139](../../../docs/adr/ADR-139-code-map-read-access.md).

List and search expose only live `project` entities and `concept` entities with
`module`, `function`, `datatype`, or `interface` subtypes. Project rows have a null
`project_id`; code rows derive their containing project through live, map-local
`contains` edges, including nested declarations. List orders by name then id, with
a default page size of 100 and maximum 500. Search treats the non-empty query as a
literal name substring, using Unicode lowercase comparison; exact matches rank
above prefixes, then interior matches, with id breaking ties. Its default page
size is 20 and maximum 200. Both return `items` and a nullable `next_cursor` bound
to the map's registration generation and all result filters. Reusing a cursor
with another map, registration or filter is an error.

Dependencies follow live map-local `depends_on` edges of every dependency scope,
including normal, dev and build dependencies. Direction defaults to `both`;
`incoming` and `outgoing` are also accepted. Depth defaults to 2 (maximum 10), and
the total node limit defaults to 200 (maximum 1000), counting the root. Nodes order
by breadth-first depth then id. `truncated` reports whether the node cap omitted
reachable nodes within the requested depth. The response retains every dependency
edge between returned nodes, including cross and back edges.

## Runtime surface

The pack depends on `kg`, registers the finding hook and vocabulary, and contributes seven verbs.

`code.ingest` is the L1 manifest + L1.5 import-scan source ingester targeting a dedicated map
database, with an opt-in L2 Rust symbol tier. Its optional `tiers` array accepts `l1`, `l1.5`, and
`l2`. Omission or `null` preserves the L1+L1.5 default with L2 disabled; an empty array performs no
graph writes. Target opening and schema initialization still occur. When L2 is disabled, its five
report counters are omitted so the existing default report shape is unchanged. Arguments are
deserialized through a closed typed schema (`path`, `db`,
`languages`, and `tiers`), so unknown names fail before filesystem or database access. The report's
sorted `languages` array names languages actually observed by a selected tier, not the caller's
requested filter. `findings.json` ingestion is an admin CLI path through `kkernel
code-ingest`, not an MCP operation. Its v2 finding identity is repository/project-scoped and carries
a deterministic v1 UUID witness without rewriting legacy curated rows. Unknown dispatch attempts fail
with `RuntimeError::InvalidInput` rather than silently succeeding.

An explicit `db` must be an absolute, plain filesystem path to an existing regular file. `file:`
URIs, `?` query syntax, and relative paths are refused during parameter validation, before source
or target filesystem probes. Missing and non-file targets are refused with
`RuntimeError::InvalidInput` naming the path before the target runtime is constructed. A deliberately
pre-created empty dedicated file may initialize and migrate. Omitting `db` still creates the default
`<path>/.khive/code-map.db` when needed. This path-level courtesy preflight protects against path
typos; it does not pin an inode or prevent concurrent unlink/replacement between the check and
SQLite open. Both explicit
and default targets are checked against every production database this process knows: the default
anchor, its runtime database, every declared backend, each adjacent events database, and their
SQLite companions. A declared backend reached through a symlink protects companions beside both
the declared name and its physical database. A target's final-component symlink is refused,
including a dangling default-map link or a link to an otherwise dedicated map. Symlinks in parent
directories retain the existing normalized path and identity checks. Existing files are compared by
file identity to catch hard links; missing members use normalized paths. An unrelated database
unknown to this process is
outside this preflight fence.

The dedicated map is an ordinary khive database, not a private code-pack format. Every
non-blocked entity upsert also updates its FTS document, and `code.ingest` reports the completed
count as `fts_indexed`; a failed FTS write fails the ingest instead of returning an unqualified
success for an unsearchable map. Point a normal `kkernel` process at the map through a
`[[backends]]` entry in a selected config to use generic KG reads such as `search`, `resolve`,
`neighbors`, `traverse`, and `context`. `kkernel code-audit` remains the separate policy-driven,
read-only report surface for the same database.

L2 recovery records versioned `l2_sweep_runs` entries on each participating project, keyed by
language. A fresh UUID v4 identifies an invocation independently of its caller-supplied time.
The attempted marker shares the project mutation that advances `sweep_clock`. Without a valid,
matching completed predecessor and visible clock, encountered files execute the real parsing,
persistence and resolution path even when their hashes match. A completed predecessor retains
the unchanged-file fast path and the exact predecessor-stamp guard for natural edges; recovery
does not promote removed references, manual edges or unvisited files.

Completion follows all file, pending-write, resolution and edge-refresh work. Only a whole
manifest-governed owner may complete. Reaching an owner through the directory-name fallback
disqualifies that owner for the entire invocation: it neither reuses a predecessor nor publishes
completion, and therefore pays the real re-observation cost on each call. No-L2 calls write no
L2 markers. A successful completion adds one guarded project mutation, one `projects_updated`
and one successful `fts_indexed` write, with the corresponding entity revision/version advance.

These guarantees cover sequential invocations, not overlapping writers. A completion row can
commit before its following FTS write fails: the caller receives the existing error while graph
completion remains durable. Completion describes observed coverage, including existing read,
parse and gate skips; skipped files' historical-edge strand and multiple project roots sharing
one owner (#3752) remain outside the recovery guarantee. See ADR-085 Amendments 14 and 15.

Before each guarded entity insert or replacement, source ingest rejects the runtime-owned
top-level `khive:secret_gate` property using the shared reservation validator. This includes a
property retained from an existing map row; reingestion cannot carry an unverified stamp into a
new candidate. The refusal leaves that entity and its FTS document unchanged. This is a per-write
boundary, not a transaction over the entire source sweep. An identically spelled key nested in
ordinary property data remains subject to scanning and is not reserved.
