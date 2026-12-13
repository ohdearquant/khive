# khive — Developer Guide

**What this is**: A research knowledge graph runtime. Typed entities, closed edge ontology,
hybrid search, GQL/SPARQL queries — all in a single ~21MB Rust binary over MCP stdio (see #1055;
measure a fresh `main` build before citing an exact figure — it drifts).

[crates.io](https://crates.io/crates/khive-mcp) | Apache 2.0 | version: `crates/Cargo.toml`

---

## Scope and intent

khive is a **structured persistence layer for AI research agents**. An agent reads papers, forms
concepts, links ideas, records decisions — khive gives that work a typed, queryable graph that
persists across sessions.

It is NOT a general-purpose database, a vector DB, or a chat memory system. It has opinions:
9 entity kinds, 20 edge relations, 5 note kinds — all closed sets. If your data doesn't fit the
schema, change how you model it, not the schema. Schema changes require an ADR.

---

## Data vs. view — the principle most violated here

Data is **history-preserving**: it records what happened and marks state. The query/view layer
decides **what is shown**. Different layers — never conflate them.

"Don't show stale / superseded / non-current info" is **always a view problem — never a reason
to delete, mutate, copy, or transfer data to "fix" what a query returns.** That's the currency
rule.

(Distinct from correctness. If a stored record is actually _wrong_, use the curation verbs —
`update` / `delete` / `merge` per [ADR-014](docs/adr/ADR-014-curation-operations.md). Curation
modifies data deliberately; the view-layer rule doesn't apply to deliberate correction.)

`supersedes` means _precisely_: keep the old record, mark it superseded; what a query returns is
a separate view-layer decision (filter superseded — do **not** rewrite or transfer its edges).

**Tell:** if you are mutating / copying / transferring stored relationships to make a _query
result_ look right, stop — wrong layer.

Corollary: the rule for any typed relation lives in its ADR (and consumer ADRs). If your intended
behavior isn't written there, it is an unspecified design decision → escalate, do not invent.

---

## Architecture (what ships today)

```
┌──────────────────────────────────────────────────────────────┐
│  kkernel        — binary frontend (`crates/kkernel/src/main.rs`) │
│  Ships the CLI (`kkernel::cli`) and hosts the MCP server via │
│  `kkernel mcp`. Auto-spawns `kkernel mcp --daemon` for warm  │
│  ANN/embedder state (ADR-049); daemon keeps indexes hot      │
│  across sessions.                                             │
└──────────────────────────────────────────────────────────────┘
                            ↕ links
┌──────────────────────────────────────────────────────────────┐
│  khive-mcp      — MCP server library, no binary of its own    │
│  1 tool: `request` (ADR-016) — parses DSL,                   │
│  dispatches verb ops through the VerbRegistry                │
└──────────────────────────────────────────────────────────────┘
                            ↕ VerbRegistry dispatch
┌──────────────────────────────────────────────────────────────┐
│  Linked packs (`RuntimeConfig::built_in_packs()`):            │
│  kg in a default build; optional features add further packs.   │
│  Telemetry requires explicit selection and configuration.     │
│  khive-vcs         — KG versioning: snapshots/branches (ADR-010)    │
│  khive-merge       — KG merge algorithm (ADR-010, forward-deployed,  │
│                       excluded from workspace members)               │
└──────────────────────────────────────────────────────────────┘
                            ↕ in-process
┌──────────────────────────────────────────────────────────────┐
│  khive-runtime — composable Service API + VerbRegistry       │
│  khive-request — DSL parser (function-call + JSON forms)     │
│  khive-query   — GQL/SPARQL → SQL compiler                   │
│  khive-db      — SQLite storage + FTS5 TextSearch + sqlite-vec VectorStore compatibility │
│  retrieval     — khive-retrieval/fusion/bm25/hnsw/vamana engines and fusion primitives   │
│  khive-storage — contracts + neutral request context          │
│  khive-score   — deterministic i64 scoring                   │
│  khive-types   — domain types + Pack trait                   │
└──────────────────────────────────────────────────────────────┘
```

Dependency chain (storage stack): `types → score → storage → db → query → runtime → packs → khive-mcp → kkernel`.
Side input: `request → mcp` (the DSL parser is consumed only at the MCP dispatch boundary;
packs do not depend on it).

Future layers (HTTP gateway, frontend, LNDL frontend in `khive-request`) are planned but
not shipped.

---

## Directory map

| Path                                    | Purpose                                                                                                                                                                                                                                                                                                                                                                           |
| --------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `crates/khive-types`                    | Domain types: Entity, Note, Event, EntityKind, EdgeRelation, Pack trait                                                                                                                                                                                                                                                                                                           |
| `crates/khive-score`                    | Deterministic i64 fixed-point scoring + RRF                                                                                                                                                                                                                                                                                                                                       |
| `crates/khive-storage`                  | Capability contracts plus backend-neutral request cancellation/deadline context                                                                                                                                                                                                                                                                                                   |
| `crates/khive-db`                       | SQLite backend; FTS5 trigram TextSearch; current sqlite-vec VectorStore compatibility                                                                                                                                                                                                                                                                                             |
| `crates/khive-db-postgres`              | Postgres backend ([ADR-228](docs/adr/ADR-228-postgres-storage-backend.md)); the client dependencies behind the off-by-default `postgres` feature                                                                                                                                                                                                                                  |
| `crates/khive-retrieval`                | Hybrid retrieval primitives over dense, lexical, graph, and fusion signals                                                                                                                                                                                                                                                                                                        |
| `crates/khive-fusion`                   | RRF, weighted, union, vector-only, and keyword-only fusion strategies                                                                                                                                                                                                                                                                                                             |
| `crates/khive-bm25`                     | BM25 keyword index                                                                                                                                                                                                                                                                                                                                                                |
| `crates/khive-hnsw`                     | HNSW vector index                                                                                                                                                                                                                                                                                                                                                                 |
| `crates/khive-vamana`                   | Vamana ANN index used by knowledge search                                                                                                                                                                                                                                                                                                                                         |
| `crates/khive-query`                    | GQL + SPARQL parsers, AST validation, SQL compiler                                                                                                                                                                                                                                                                                                                                |
| `crates/khive-runtime`                  | Service API + VerbRegistry + PackRuntime trait                                                                                                                                                                                                                                                                                                                                    |
| `crates/khive-runtime-production-tests` | Private test consumer that exercises the runtime audit batcher without test-only features                                                                                                                                                                                                                                                                                         |
| `crates/khive-request`                  | Request DSL parser (function-call + JSON forms, `\|` chains with `$prev`; LNDL planned)                                                                                                                                                                                                                                                                                           |
| `crates/khive-pack-kg`                  | KG pack: vocabulary, 31 verb handlers, kind validation                                                                                                                                                                                                                                                                                                                            |
| `crates/khive-pack-gtd`                 | GTD pack: 9 verbs over notes (assign / next / complete / tasks / transition / census / counts / repair / revisit)                                                                                                                                                                                                                                                                 |
| `crates/khive-pack-memory`              | Memory pack: `remember`/`recall`/`feedback` verbs, decay-weighted recall ([ADR-021](docs/adr/ADR-021-memory-pack.md))                                                                                                                                                                                                                                                             |
| `crates/khive-pack-brain`               | Brain pack: profile management registry, Bayesian routing/feedback verbs                                                                                                                                                                                                                                                                                                          |
| `crates/khive-pack-comm`                | Comm pack: threaded messaging, inbox/delivery/cursor/suppression verbs (twenty public `comm.*` verbs)                                                                                                                                                                                                                                                                             |
| `crates/khive-pack-schedule`            | Schedule pack: `schedule.remind`/`schedule`/`agenda`/`cancel` over `scheduled_event` notes                                                                                                                                                                                                                                                                                        |
| `crates/khive-pack-knowledge`           | Knowledge pack: domain/atom corpus verbs, search, compose, suggest                                                                                                                                                                                                                                                                                                                |
| `crates/khive-pack-session`             | Session pack: note-backed storage/list/resume/export verbs and scoped transcript search                                                                                                                                                                                                                                                                                           |
| `crates/khive-pack-git`                 | Git pack: note kinds, `git.digest`, write verbs `git.commit`/`branch`/`update_ref`/`push`, dev-loop verbs ([ADR-088](docs/adr/ADR-088-git-lifecycle-pack.md), [ADR-108](docs/adr/ADR-108-git-write-surface.md), [ADR-182](docs/adr/ADR-182-git-dev-loop-verbs.md))                                                                                                                |
| `crates/khive-pack-code`                | Code pack: code concept vocabulary, finding-note lifecycle, `code.ingest` ([ADR-085](docs/adr/ADR-085-code-pack.md))                                                                                                                                                                                                                                                              |
| `crates/khive-pack-workspace`           | Workspace pack: `workspace` entity vocabulary and membership rules; zero verbs                                                                                                                                                                                                                                                                                                    |
| `crates/khive-pack-tool`                | Tool pack: capability registry (`tool.register`/`describe`/`list`/`suggest`/`ingest`) use policy (`tool.check`/`policy`/`request`/`grant`/`deny`/`revoke`) and `tool.call` ([ADR-180](docs/adr/ADR-180-tool-pack.md))                                                                                                                                                             |
| `crates/khive-pack-exec`                | Exec pack: `exec.tree`/`tree_get`/`tree_put`/`tree_diff`, `exec.run` of one registered tool in a seatbelt sandbox over a materialized tree, `exec.receipt`/`runs`/`events`/`identity` ([ADR-181](docs/adr/ADR-181-exec-verb-sandboxed-run.md))                                                                                                                                    |
| `crates/khive-pack-blob`                | Blob pack: `blob.put`/`blob.get`/`blob.stat` over the `BlobStore` CAS trait ([ADR-111](docs/adr/ADR-111-blob-store.md))                                                                                                                                                                                                                                                           |
| `crates/khive-pack-moodboard`           | Opt-in experimental visual-asset ingest, exact descriptor-space retrieval, and actor-scoped calibrated pairwise preference learning using BlobStore, Lattice embeddings, named Khive vectors, and a FANN serving head ([ADR-148](docs/adr/ADR-148-moodboard-visual-retrieval-pack.md), [ADR-149](docs/adr/ADR-149-moodboard-preference-learning.md)); not in the default pack set |
| `crates/khive-pack-agent`               | Agent pack: spawn/resume/suspend/observe/kill wire surface; registered when linked ([ADR-142](docs/adr/ADR-142-agentic-process-runtime.md))                                                                                                                                                                                                                                       |
| `crates/khive-pack-template`            | Reference scaffold for dynamically registered packs; developer-only, not in the default pack set                                                                                                                                                                                                                                                                                  |
| `crates/khive-pack-formal`              | Formal-methods pack: typed edge endpoint rules for six formal-math concept subtypes (theorem, definition, structure, instance, axiom, goal); pure ontology, no verbs ([ADR-069](docs/adr/ADR-069-subject-model.md)); not in the default pack set                                                                                                                                  |
| `crates/khive-subject`                  | Subject model library ([ADR-069](docs/adr/ADR-069-subject-model.md)): `OntologySpec` contract, Lean JSONL scanner and formal-math extractor producing typed graph operation plans; starts no server and writes no database                                                                                                                                                        |
| `crates/khive-pack-web`                 | Web pack: site/page/resource ontology and fetch/extract/ingest/search/refresh verbs ([ADR-191](docs/adr/ADR-191-web-pack-ontology-and-operations.md)); linked only with the `pack-web` feature, which is off by default; not in the default pack set                                                                                                                              |
| `crates/khive-pack-telemetry`           | Telemetry pack: configured telemetry routing and bounded rollups over existing streams ([ADR-184](docs/adr/ADR-184-telemetry-pack.md)); linked only with the `pack-telemetry` feature, which is off by default; not in the default pack set                                                                                                                                       |
| `crates/khive-pack-charter`             | Charter pack: charters compiled from a declarative language over a phrase registry, recorded runs advanced by observations, twelve `charter.*` verbs ([ADR-193](docs/adr/ADR-193-charter-runs.md), [ADR-208](docs/adr/ADR-208-charter-workflows.md)); not in the default pack set                                                                                                 |
| `crates/khive-pack-forms`               | Forms pack: a typed graph of printed forms (issuers, forms, sections, items, fields, choice values, printed rules), one field per meaning across forms and wordings, ten `forms.*` verbs ([#6858](https://github.com/ohdearquant/khive/issues/6858)); not in the default pack set                                                                                                 |
| `crates/khive-pack-operation`           | Operation pack: operation types published once as data (slots, steps, and the rules that ask or skip a step), operations that grow only by appended bindings, facts and acts, and a frontier read of the acts owed, the acts blocked and the slots still unbound; eighteen `operation.*` verbs (ADR-222); not in the default pack set                                             |
| `crates/khive-pack-projects`            | Projects pack: the project stores a server serves, one per registered repository, read through the graph verbs with a `project` selector; `projects.list` and `projects.describe` gated on each project's maintainers ([ADR-226](docs/adr/ADR-226-project-stores-and-the-projects-pack.md)); not in the default pack set                                                          |
| `crates/khive-brain-core`               | Brain primitives: Beta posteriors, section types, profile state, weight derivation (used by `khive-pack-brain`)                                                                                                                                                                                                                                                                   |
| `crates/khive-changeset`                | KG change-set op-list model and NDJSON-delta codec                                                                                                                                                                                                                                                                                                                                |
| `crates/khive-graph-diff`               | Deterministic I/O-free diffs between graph states supplied as entity, edge and note NDJSON ([ADR-101](docs/adr/ADR-101-kg-changeset-model.md))                                                                                                                                                                                                                                    |
| `crates/khive-rule-evaluator`           | Pure configurable graph rule evaluation over a captured NDJSON view; no I/O, no ambient clock                                                                                                                                                                                                                                                                                     |
| `crates/khive-fold`                     | Fold, Anchor, Objective, and Selector primitives with deterministic ordering                                                                                                                                                                                                                                                                                                      |
| `crates/khive-quant`                    | SQ8 scalar quantization codecs for approximate distance computation in ANN indexes                                                                                                                                                                                                                                                                                                |
| `crates/khive-text`                     | Text analysis primitives: tokenization, normalization, filtering                                                                                                                                                                                                                                                                                                                  |
| `crates/khive-fs`                       | Descriptor-relative filesystem primitives and thread errno access for Unix (leaf crate, no khive dependencies)                                                                                                                                                                                                                                                                    |
| `crates/khive-lion-core`                | Lion microkernel: production types, state machine and kernel API                                                                                                                                                                                                                                                                                                                  |
| `crates/khive-capability`               | Process-local sealed grants, attenuating delegation and namespace-scoped validation over one `khive-lion-core` kernel                                                                                                                                                                                                                                                             |
| `crates/khive-gate`                     | Authorization request/decision/obligation/audit/gate interfaces ([ADR-018](docs/adr/ADR-018-authorization-gate.md))                                                                                                                                                                                                                                                               |
| `crates/khive-gate-rego`                | Rego policy backend for `khive-gate::Gate`, powered by `regorus`                                                                                                                                                                                                                                                                                                                  |
| `crates/khive-vcs`                      | KG versioning: content-addressed snapshots, branch pointers, push/pull ([ADR-010](docs/adr/ADR-010-kg-versioning.md))                                                                                                                                                                                                                                                             |
| `crates/khive-vcs-adapters`             | Pure KG import format adapters and intermediate wire records (consumed by `khive-vcs`)                                                                                                                                                                                                                                                                                            |
| `crates/khive-merge`                    | KG merge: three-way merge with LCA walk, conflict enum, strategy shortcuts ([ADR-010](docs/adr/ADR-010-kg-versioning.md), [ADR-020](docs/adr/ADR-020-git-native-kg-implementation.md)); forward-deployed v2, excluded from workspace members                                                                                                                                      |
| `crates/khive-repo-showcase`            | Deterministic `khive.repo.v1` repository showcase bundle exporter ([ADR-147](docs/adr/ADR-147-repo-showcase-bundle.md)), used by `kkernel`                                                                                                                                                                                                                                        |
| `crates/khive-channel`                  | Channel transport abstraction: `Channel` trait, `ChannelEnvelope`, `ChannelRegistry` ([ADR-056](docs/adr/ADR-056-channel-transport-layer.md))                                                                                                                                                                                                                                     |
| `crates/khive-channel-email`            | Email (SMTP/IMAP) channel adapter implementing the `Channel` trait                                                                                                                                                                                                                                                                                                                |
| `crates/khive-channel-telegram`         | Telegram Bot API channel adapter implementing the `Channel` trait                                                                                                                                                                                                                                                                                                                 |
| `crates/khive-wire-protocol`            | Frame protocol for the tailnet wire transport: frame kinds, handshake state machine, error taxonomy and length-prefixed codec; no async I/O ([ADR-137](docs/adr/ADR-137-tailnet-wire-transport.md))                                                                                                                                                                               |
| `crates/khive-mounts`                   | Operator-configured, pinned stdio MCP tool sources dispatched on the ordinary verb path                                                                                                                                                                                                                                                                                           |
| `crates/khive-mcp`                      | MCP server library — single `request` tool over VerbRegistry; ships no binary of its own, hosted by `kkernel mcp`                                                                                                                                                                                                                                                                 |
| `crates/kkernel`                        | Binary frontend — CLI (`kkernel::cli`) and admin/management library; hosts the MCP server and auto-spawns the warm-state daemon                                                                                                                                                                                                                                                   |
| `docs/adr/`                             | Architecture Decision Records (the design contract)                                                                                                                                                                                                                                                                                                                               |
| `marketplace/`                          | The `khive` umbrella Claude Code plugin (one skill per pack + kg agents) — install via `/plugin install`                                                                                                                                                                                                                                                                          |
| `tests/smoke_test.py`                   | End-to-end binary smoke test (drives every verb via the `request` DSL)                                                                                                                                                                                                                                                                                                            |
| `scripts/publish.sh`                    | Publish all crates to crates.io in dependency order                                                                                                                                                                                                                                                                                                                               |

---

## Closed taxonomies (DO NOT extend without an ADR)

### 9 entity kinds ([ADR-001](docs/adr/ADR-001-entity-kind-taxonomy.md), [ADR-048](docs/adr/ADR-048-knowledge-section-profiles.md))

`concept` | `document` | `dataset` | `project` | `person` | `org` | `artifact` | `service` | `resource`

### 20 edge relations ([ADR-002](docs/adr/ADR-002-edge-ontology.md) base 15; [ADR-055](docs/adr/ADR-055-epistemic-edge-relations.md) +2 epistemic; [ADR-191](docs/adr/ADR-191-web-pack-ontology-and-operations.md) `links_to`; [ADR-196](docs/adr/ADR-196-located-in-relation.md) `located_in`; [ADR-197](docs/adr/ADR-197-owns-relation.md) `owns`)

Structure: `contains` | `part_of` | `instance_of` | `links_to` | `located_in`
Derivation: `extends` | `variant_of` | `introduced_by` | `supersedes`
Provenance: `derived_from`
Temporal: `precedes`
Dependency: `depends_on` | `enables`
Implementation: `implements`
Lateral: `competes_with` | `composed_with`
Annotation: `annotates`
Epistemic: `supports` | `refutes`
Ownership: `owns` (owner → owned; person → org or org → org)

### 5 note kinds ([ADR-013](docs/adr/ADR-013-note-kind-taxonomy.md))

`observation` | `insight` | `question` | `decision` | `reference`

Entity and note kinds are **pack-owned** ([ADR-017](docs/adr/ADR-017-pack-standard.md)) — the
`kg` pack declares them as static vocabulary; the runtime validates against all loaded packs.
Edge relations remain a **closed enum** (compile-time). Ad-hoc kinds/relations are rejected,
not silently accepted.

The per-relation **endpoint contract** (which `(source, relation, target)` triples are legal)
is the ADR-002 base contract _plus_ any pack-declared additions
([ADR-017](docs/adr/ADR-017-pack-standard.md) §"Pack-extensible edge endpoints"). The GTD pack
uses this to allow `depends_on` between two `task` notes — base contract alone would reject a
note source for non-`annotates` relations. Rules are additive only; packs cannot tighten the
base contract.

---

## MCP tool surface (one tool: `request` — ADR-016)

The MCP server exposes a single tool named `request` that accepts a verb-dispatch DSL string
and routes each parsed op through the loaded packs. Verb taxonomy and semantics are unchanged
from ADR-023 — only the wire shape moved.

```
# Single op
request(ops="verb(arg=value, arg=value)")

# Parallel batch (max 100, no inter-op ordering)
request(ops="[v1(...), v2(...), v3(...)]")

# JSON form (equivalent)
request(ops="[{\"tool\":\"v1\",\"args\":{...}}, ...]")
```

Verbs come from whichever packs are loaded via `KHIVE_PACKS` (env) or `--pack` (CLI). By default,
linked packs load except telemetry. A default build links kg; `operations` adds forms and operation,
and `full` links all packs. The aggregate is registry-discovered with `verbs()`; the `code` pack contributes `code.list`, `code.search`,
and `code.deps` for registered-map reads (ADR-139), plus `code.ingest`
(ADR-085 Amendment 2, PR #1039 — L1 manifest + L1.5 import-scan source ingest into a
dedicated map database); its `finding` note kind and `findings.json` batch ingest are
still reached only through the `kkernel code-ingest` admin CLI path (ADR-085 Amendment
3), never the MCP verb surface; git contributes
commit/issue/pull_request note kinds, a batch ingester, the git.digest and git.ingest_cursor verbs
(ADR-088 Amendment 1), four write verbs — git.commit / git.branch / git.update_ref / git.push — that
shell to system git with hardened, allowlisted argv construction and unconditional force-push denial
(ADR-108), and thirty-four dev-loop verbs — git.init / git.status / git.log / git.is_ancestor / git.diff / git.checkout /
git.fetch / git.merge / git.pr_open / git.pr_review / git.pr_merge / git.pr_state / git.pr_list / git.issue / git.issue_list / git.issue_open / git.issue_comment / git.issue_close / git.pr_edit / git.pr_close / git.pr_comment / git.check_cancel / git.check_rerun / git.pr_ready / git.pr_update_branch / git.check_log / git.check_runs / git.runs / git.run_jobs / git.job_log / git.branch_delete / git.gates / git.receipts / git.reconcile (ADR-182);
comm.probe (#644) added 2026-07-07; brain.event_counts (ADR-103 Stage 1, #724
Ask A) added 2026-07-08; resolve (kg) added 2026-07-09; workspace (#873) contributes zero verbs,
adding only the `workspace` entity kind and `contains` endpoint rules to git/gtd/session notes;
blob contributes nine verbs: blob.put/blob.get/blob.stat (ADR-111),
blob.begin/blob.put_part/blob.commit/blob.abort (ADR-173), and blob.import/blob.export
for opt-in local file transfers, over the `BlobStore` content-addressed storage trait;
a normal file-backed boot installs a default `FsBlobStore`
beside the database file with no config needed, and the storage verbs stay unconfigured only
against an in-memory backend;
regenerate via `request(ops="verbs()")` before editing this line).

### KG pack verbs (31 — ADR-017, ADR-046, ADR-089, ADR-174)

`create`, `list`, and `search` take a `kind` discriminant. It accepts either the substrate-level
name (`entity`, `note`, `edge`) **or** a pack-registered granular kind (`concept`, `document`,
`task`, `observation`, …). The registry resolves which substrate the granular form lives in.
Mixing a granular `kind` with a contradicting `entity_kind`/`note_kind` sub-filter is rejected.

| Verb              | Args                                                                                                              | What it does                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| ----------------- | ----------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `apply_changeset` | `delta` (complete canonical NDJSON)                                                                               | Apply up to 2,000 ordered operations with captured preimages in one writer transaction                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `create`          | `kind=<substrate\|granular>` + fields                                                                             | Create an entity or note                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `get`             | `id?` (UUID) or `key?` (note key), `kind?`, `note_kind?`, `include_deleted?`, `parse_content?`                    | Fetch any record — auto-detects entity/note/edge                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `attach`          | `id`, `role`, `bytes`, `media_type?`                                                                              | Add or replace a role-keyed attachment on an existing entity or note from base64 bytes.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `list`            | `kind=<substrate\|granular>\|edge` + filters                                                                      | Structured browse with pagination                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `stats`           | —                                                                                                                 | Return aggregate KG substrate counts (entities, edges, notes)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `count`           | `kind`, `group_by`, `verb?`, `actor?`, `since?`, `until?`                                                         | Count stored events (`kind=event`) grouped by verb, kind or actor over caller-visible namespaces                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `schema`          | —                                                                                                                 | Report the full loaded vocabulary and declared edge endpoint matrix with counts and a content hash; takes no filters                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `update`          | `id` + patch fields                                                                                               | Patch an entity, note or edge; accepted fields depend on the substrate                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `delete`          | `id`, `hard?`                                                                                                     | Soft-delete (default) or hard-delete with edge cascade                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `restore`         | `id`, `kind?`                                                                                                     | Restore a caller-owned soft-deleted record; live record = idempotent no-op; a note whose key is held by a live note is refused                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `merge`           | `into_id`, `from_id`, `kind?`, `strategy?`, `content_strategy?`, `dry_run?`, `force?`, `reason?`                  | Deduplicate two entities or notes (ADR-039)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `search`          | `kind=<substrate\|granular>`, `query`                                                                             | Hybrid FTS5 + vector search with RRF fusion                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `link`            | `source_id`, `target_id`, `relation`                                                                              | Create a typed directed edge                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `neighbors`       | `id`, `direction?`, `relations?`, `include_entity_type?`                                                          | Immediate graph neighbors; `include_entity_type=true` adds entity subtype to each hit                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `traverse`        | `ids`, `max_depth?`, `direction?`, `relations?`, `min_weight?`, `limit?`, `include_roots?`, `include_properties?` | Bounded BFS: ≤100 roots, depth ≤10, default/max 100/1,000 results per root, shared 100k-row/5s storage-expansion budget                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `query`           | GQL or SPARQL string, `page_size?` (`limit?` deprecated alias)                                                    | Deterministically paged pattern matching compiled to SQL; GQL continues with `SKIP next_offset`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `stream.append`   | `stream`, `record`, `expected_seq?`, `fence?`                                                                     | Append one immutable JSON record with a dense per-stream sequence; `expected_seq` is checked in the same transaction                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `stream.read`     | `stream`, `after?`, `limit?`                                                                                      | Read entries after an exclusive sequence in ascending order, with `floor_seq`, `head_seq` and `next_after` from one snapshot                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `stream.stat`     | `stream`                                                                                                          | Read a stream's count, `floor_seq` and `head_seq` in one snapshot                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `stream.truncate` | `stream`, `before_seq`                                                                                            | Hard-delete entries below an exclusive sequence while retaining the stream floor and head                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `stream.batch`    | `ops`, `fence?`, `observed?`, `atomic?`                                                                           | Run append and keyed write members in one request, atomically (default when `fence` is set) or per member                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `propose`         | `title`, `description`, `changeset`                                                                               | Create an event-sourced change proposal (ADR-046)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `review`          | `id`, `decision`, `comment?`                                                                                      | Approve, reject, or comment on a proposal                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `withdraw`        | `id`, `rationale?`                                                                                                | Rescind an open proposal (proposer-only)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `resolve`         | `refs`, `kind?`, `limit?`                                                                                         | Resolve natural-language references to ids (id passthrough, recent-ring, hybrid-search fallback)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `verbs`           | `category?`, `pack?`                                                                                              | List all MCP-callable verbs registered on this server                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `context`         | `query?`, `entity_ids?`, `hops?`, `budget?`, `relations?`, `direction?`, `limit?`, `fanout?`                      | Entity-anchored graph context in one call (ADR-089)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `whoami`          | —                                                                                                                 | Report the caller's already-resolved identity and namespace scope; never returns credentials                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `scan`            | `content`, `name?`, `properties?`                                                                                 | Would the secret gate refuse this note body: detector, field, exact refusal text, masked preview; no write                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `db_diagnostics`  | `backend?`, `size_composition?`                                                                                   | Writer-contention, graph-edge integrity, FTS5 segment/maintenance, and WAL/checkpoint diagnostics: aggregate plus pooled/standalone/writer-task acquisition counters, pooled checkout timeouts, audit failures, build identity, duplicate edge-ID and list-ledger counts, bounded one-row FTS structure readings, checkpoint/FTS maintenance counters, PASSIVE checkpoint probe, WAL file size, and explicitly qualified WAL-pin census. The probe may backfill WAL frames (normal checkpoint I/O); it never changes logical state, increments write-traffic acquisitions, escalates to TRUNCATE, or deletes sidecar evidence |

### GTD pack verbs (9 — ADR-019)

When linked, the pack loads by default; a non-empty `KHIVE_PACKS` or `--pack` list replaces that set, so it
must name `gtd`. Adds the `task` note kind.

| Verb             | Args                                                                                        | What it does                                                           |
| ---------------- | ------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------- |
| `gtd.assign`     | `title`, `priority?`, `status?`, `assignee?`, `due?`, `revisit_at?`, `depends_on?`, `tags?` | Create a task (defaults: status=inbox, priority=p2)                    |
| `gtd.next`       | `limit?`, `assignee?`                                                                       | List actionable tasks (status ∈ next/active), priority-sort            |
| `gtd.complete`   | `id`, `status?` (`done` or `cancelled`), `result?`                                          | Validate a terminal transition (default `done`), record `completed_at` |
| `gtd.tasks`      | `status?`, `assignee?`, `priority?`, `limit?`, `offset?`, `revisit_due?`                    | Filtered task listing                                                  |
| `gtd.transition` | `id`, `status`, `note?`, `revisit_at?`                                                      | Explicit lifecycle change with `can_transition` validation             |
| `gtd.census`     | `include_candidates?`, `limit?`, `cursor?`                                                  | Read-only task timestamp evidence and bounded candidates               |
| `gtd.counts`     | `assignee`, `tag?`, `limit?`, `include_revisit?`                                            | Per-status counts for one assignee; open rows of one tag, no bodies    |
| `gtd.repair`     | `items`, `apply?`                                                                           | Preview or explicitly apply observed-value task repairs with audit     |
| `gtd.revisit`    | `id`, `revisit_at`, `expected_status`                                                       | Set or clear the date while the task stays parked                      |

### Memory pack verbs (7 — ADR-021)

When linked, the pack loads by default; a non-empty `KHIVE_PACKS` or `--pack` list replaces that set, so it
must name `memory`. Adds the `memory` note kind.

| Verb                      | Args                                                                                   | What it does                                                                                                                    |
| ------------------------- | -------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------- |
| `memory.remember`         | `content`, `salience?`, `decay_factor?`, `memory_type?`, `source_id?`                  | Create a memory note with salience + decay; optionally annotates a source                                                       |
| `memory.recall`           | `query`, `limit?`, `min_score?`, `min_salience?`, `memory_type?`, `tags?`, `tag_mode?` | Hybrid FTS + vector recall with RRF fusion, decay-weighted ranking                                                              |
| `memory.feedback`         | `id`, `signal`                                                                         | Emit explicit feedback on a recalled entity; updates recall posteriors                                                          |
| `memory.prune`            | `min_salience?`, `before?`, `namespace?`, `dry_run?`                                   | Soft-delete memories below a salience floor and/or past `expires_at` (curation-layer, ADR-014)                                  |
| `memory.vacuum`           | —                                                                                      | Run SQLite `VACUUM` to reclaim space freed by soft-deleted rows                                                                 |
| `memory.apply_batch`      | `batch`, `rows`, `dry_run?`                                                            | Supersede, create, skip or list up to 200 memories under one batch name; dry run by default, re-runs write only what is missing |
| `memory.supersede_census` | `cursor?`                                                                              | Page stored supersede findings in readable namespaces; pass back `next_cursor` until it is null                                 |

`get`/`update`/`delete`/`merge` resolve the substrate from the UUID, so `kind` is optional there;
`get` also accepts a note `key` in place of `id`. `create`/`list`/`search` require `kind`.

Each op returns `{ok: true, tool, result}` or `{ok: false, tool, error}`. A failed op does
NOT abort the batch — each entry has its own ok/error. The aggregate response also carries
`summary: {total, succeeded, failed}`.

---

## Coding standards

### Rust

- **Workspace**: `crates/Cargo.toml`. Always `cargo check --workspace` after changes.
- **Clippy**: `cargo clippy --workspace --all-targets -- -D warnings` must pass. No exceptions.
- **Fmt**: `cargo fmt --all -- --check`. No exceptions.
- **Tests**: `cargo test --workspace`. Run before every commit.
- **No comments by default.** Only when the WHY is non-obvious. Never explain WHAT.
- **No stubs.** If you don't know how to implement, read the source until you do.
- **No premature abstraction.** Three similar lines > a helper used once.
- **No backwards-compat shims.** If something is unused, delete it.
- **Match existing patterns.** Read the file before editing it.

### Schema changes

- **DDL lives in `.sql` files.** Schema DDL is authored in `crates/khive-db/sql/`
  and pulled into `migrations.rs` via `include_str!` — never hand-written as inline
  Rust string literals. `V1`'s body is `sql/schema.sql`.
- **Migrations only.** Schema changes go through `crates/khive-db/src/migrations.rs`.
  Add a new `VersionedMigration` (`version = <last + 1>`) pointing at a new
  `sql/NNN-<name>.sql` file. Never edit V1. (V1 is the consolidated fresh-start
  baseline — see [ADR-015](docs/adr/ADR-015-schema-migrations.md).)
- **Lint SQL.** `scripts/lint-sql.sh` loads every `crates/**/*.sql` into an
  in-memory SQLite db and checks hygiene; it runs in `make ci` and pre-commit. A
  malformed `.sql` fails before it ships.
- **Query SQL lives in `sql/<name>.sql`.** A statement stays inline only when its
  text is assembled at run time, with the statement and reason recorded in the
  crate's inline keep-list in `pack/sql_policy_tests.rs`. The source guard's
  existing exclusion for test-only schema/data fixtures remains in place.

### MCP tool changes

- The MCP server exposes exactly one tool: `request` (ADR-016). There are no per-verb tool
  files — the only schema in `crates/khive-mcp/src/tools/` is `request.rs` (the `RequestParams`
  struct).
- DSL parsing lives in the `khive-request` crate (ADR-016). Edits to the parser go there,
  not in `khive-mcp`.
- MCP server (`crates/khive-mcp/src/server.rs`) is a thin dispatch shell — calls
  `khive_request::parse_request`, then routes each parsed op through the registry. No
  business logic.
- **Verb handler logic lives in the pack** (`crates/khive-pack-kg/src/handlers/`).
- Runtime methods live in `crates/khive-runtime/src/operations.rs` (or `curation.rs`,
  `retrieval.rs`, `graph_traversal.rs`).
- **Invalid DSL** (parse/lex failure) returns RPC-level `McpError::invalid_params` from
  `request`. **Per-verb validation failure** (unknown kind, bad UUID, etc.) returns a per-op
  `{ok: false, error: "..."}` entry — the batch does not abort.

### Namespace (attribution-only — ADR-007 Rev 8, 2026-09-17)

- **Namespace is attribution, not isolation.** It is a write-stamp on records, queryable and
  filterable, available to the Gate as policy input. It is never a storage boundary.
- **By-ID ops are namespace-agnostic** (get, update, delete, merge). No `record.namespace ==
  caller_namespace` check exists at the store, runtime, or handler layer. This was the
  prior v1 behavior; it was removed by PR-A1 (commit 2607e263) and is no longer correct.
  Do not add such checks.
- **Authorization lives at one seam: the Gate** (ADR-018). Storage stores are ID-only. The
  Gate is the trust boundary.
- **The gate sees the request, never the target** (Rev 8, Rule 9). A gate check carries the actor,
  a namespace, the verb and the unresolved arguments; nothing fetches the record an id names before
  the check. A policy can refuse a verb or a caller, not a target. The namespace it carries is the
  one the request is directed at: it defaults to the identity's and is replaced by an explicit
  `namespace` argument when the call carries one, so the authenticated principal is the actor field
  and a policy comparing namespace alone is satisfiable by naming another namespace.
- **Tenant isolation is a storage-layer property** (Rev 8, Rule 9). One shared store reached
  through this surface isolates nothing between namespaces for by-ID ops, and a namespace-scoped
  credential over a shared store is not a supported deployment shape. The supported multi-tenant
  shape is one store per tenant, established by the embedder below this surface.
- **Multi-record ops default to `WHERE namespace='local'`**; the only escape is an explicit
  `namespace=` parameter from the caller.

### Edge cascade

- **Hard entity delete cascades incident edges.** No dangling references.
- Soft delete leaves edges in place — queries filter by `deleted_at IS NULL`.

---

## Development workflow

```bash
# Full CI (same as GitHub Actions)
make ci

# Individual checks
make check      # cargo check --workspace
make clippy     # clippy with -D warnings
make test       # cargo test --workspace
make fmt        # cargo fmt + deno fmt docs/
make fmt-check  # verify without modifying

# Build release binary
make build      # cargo build --workspace --release

# Build + verify Cargo's exact reported local artifact without installing or stopping the daemon
make fleet-build  # alias for the receipt-bound build + daemonless verbs() probe

# Re-run only the verification step (current build receipt, or a selected executable)
make fleet-check
make fleet-check FLEET_ARTIFACT="$HOME/.cargo/bin/kkernel"

# Build + install locally (ALWAYS use this after code changes)
make local      # depends on verify-local-artifact, then codesigns + installs kkernel → kills stale daemon
                # then /mcp in Claude Code to reconnect

# Publish to crates.io
make publish-dry  # dry run — validates all workspace crates
make publish      # live publish in dependency order
```

### Commits

Feature branches + PRs. Never push directly to main.

Conventional commits with crate scope: `feat(query): add SPARQL property filter`.

### Testing

- **Verify before claiming complete.** Run the test, check the output.
- **Report outcomes faithfully.** If tests fail, say so.
- **Integration > unit** for the MCP surface — the value is in the composition.
- **Smoke test**: `python3 tests/smoke_test.py` drives verbs through the `request` tool
  end-to-end against the default pack set: a KG pass, then gtd, memory, formal, epistemic, brain,
  comm and schedule passes (each skippable with `KHIVE_SMOKE_<NAME>=0`). Asserts `tools/list`
  returns only `request` and that its description carries the full verb catalog.

---

## ADR-driven development

Architecture Decision Records (`docs/adr/`) are the normative contract. Code implements what
ADRs specify. Changing the schema or interface requires an ADR **before** code lands.

Key ADRs for contributors:

| ADR                                                  | What it governs                                                                                                                      |
| ---------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------ |
| [001](docs/adr/ADR-001-entity-kind-taxonomy.md)      | 9 entity kinds (8 base + resource ADR-048) — don't add without this                                                                  |
| [002](docs/adr/ADR-002-edge-ontology.md)             | 15 base edge relations; +2 epistemic via ADR-055, +`links_to` via ADR-191, +`located_in` via ADR-196, +`owns` via ADR-197 = 20 total |
| [005](docs/adr/ADR-005-storage-capability-traits.md) | Storage traits — the abstraction boundary                                                                                            |
| [008](docs/adr/ADR-008-query-layer-separation.md)    | Query crate — parser/validator/compiler separation                                                                                   |
| [013](docs/adr/ADR-013-note-kind-taxonomy.md)        | 5 base note kinds                                                                                                                    |
| [015](docs/adr/ADR-015-schema-migrations.md)         | Migration system — how to change the DB schema                                                                                       |
| [016](docs/adr/ADR-016-request-dsl.md)               | Request DSL — verb-dispatch syntax for `request`                                                                                     |
| [017](docs/adr/ADR-017-pack-standard.md)             | Pack trait, `EDGE_RULES`, pack-extensible endpoints                                                                                  |
| [023](docs/adr/ADR-023-declarative-pack-format.md)   | Pack verb surface, visibility, and composition                                                                                       |
| [027](docs/adr/ADR-027-dynamic-pack-loading.md)      | Dynamic pack loading via self-registration                                                                                           |
| [028](docs/adr/ADR-028-pack-scoped-backends.md)      | Pack-scoped backends and per-pack schema declaration                                                                                 |

Full index: [docs/adr/README.md](docs/adr/README.md).

---

## What lives where

| Want to do...                                               | Edit this                                                                                                                           |
| ----------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------- |
| Add a new verb                                              | Pack handler in `crates/khive-pack-kg/src/handlers/` (or your pack); the MCP surface is `request` — no per-verb tool file to author |
| Change DSL syntax                                           | `crates/khive-request/src/parser/` + unit tests (ADR-016)                                                                           |
| Change MCP surface shape                                    | `crates/khive-mcp/src/server.rs` (ADR-016 — `request` is the only tool)                                                             |
| Add a runtime operation                                     | `crates/khive-runtime/src/operations.rs`                                                                                            |
| Change DB schema                                            | New `crates/khive-db/sql/NNN-<name>.sql` file + register it as a new `VersionedMigration` in `crates/khive-db/src/migrations.rs`    |
| Add a new entity kind                                       | `crates/khive-pack-kg/src/vocab.rs` + ADR-001 amendment                                                                             |
| Add a new edge relation                                     | **STOP** — ADR change ([ADR-002](docs/adr/ADR-002-edge-ontology.md))                                                                |
| Allow a new edge endpoint pair (e.g. note-kind→entity-kind) | Pack's `EDGE_RULES` const ([ADR-017](docs/adr/ADR-017-pack-standard.md) §"Pack-extensible edge endpoints"); additive only           |
| Add a new note kind                                         | `crates/khive-pack-kg/src/vocab.rs` + ADR-013 amendment                                                                             |
| Add a new pack                                              | New crate implementing `Pack` + `PackRuntime` ([ADR-017](docs/adr/ADR-017-pack-standard.md))                                        |
| Fix a query parser bug                                      | `crates/khive-query/src/parsers/` + add regression test                                                                             |
| Fix a storage bug                                           | `crates/khive-db/src/stores/` + test                                                                                                |

---

## Anti-patterns

- **Don't add a language SDK.** MCP is the universal interface. No Python/TS/Go client library.
- **Don't reimplement KG primitives outside `crates/`.** If you need entity CRUD in another
  language, call the MCP server — don't rewrite the storage logic.
- **Don't silently coerce invalid input.** Invalid entity kinds, note kinds, and edge relations
  must return errors with the valid values listed. Never `unwrap_or_default()`.
- **Don't add namespace checks to by-ID ops.** By-ID methods (get, update, delete, merge)
  are namespace-agnostic by design (ADR-007 Rev 6). Authorization is at the Gate. Adding
  `record.namespace == caller_namespace` post-fetch checks is the prior v1 bug pattern; it
  was removed by PR-A1 and must not return.
- **Don't edit V1 migrations.** Append a new version. V1 is immutable on existing databases.
- **Don't store research findings only as notes.** Notes are for context; entities + edges
  are for structure. If a concept is worth naming, it's an entity.
- **Don't optimize before measuring.** The bottleneck is rarely where you think.

---

## Cross-references

- **[lattice-embed](https://crates.io/crates/lattice-embed)**: Local embedding model inference.
  Consumed as a Rust dependency by `khive-runtime` (ADR-012).
- **[AGENTS.md](AGENTS.md)**: Guide for AI agents _using_ khive (not developing it).
