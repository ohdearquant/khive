# ADR-226: Project Stores and the Projects Pack

- **Status:** Proposed. Two questions stay open (see Open questions); no code settles either before this record does.
- **Date:** 2026-12-03
- **Grounding commit:** `22f72f08c1958eb42289e110ffe5bcbd72e4fece`
- **Depends on:** [ADR-028](ADR-028-pack-scoped-backends.md), [ADR-139](ADR-139-code-map-read-access.md),
  [ADR-046](ADR-046-event-sourced-proposals.md)
- **Relates to:** [ADR-029](ADR-029-substrate-coordinator.md), [ADR-085](ADR-085-code-pack.md),
  [ADR-099](ADR-099-bulk-apply-atomic-units.md), [ADR-137](ADR-137-tailnet-wire-transport.md),
  [ADR-220](ADR-220-routing-command-verbs-to-the-callers-computer.md),
  [ADR-225](ADR-225-verified-reviewer-for-proposal-decisions.md)

It does not change the status of any other record.

## Direction this record serves

The owner's direction, rendered in English:

- One database per repository, holding the useful development context of that repository.
- A projects pack that reaches the different projects.
- Knowledge graphs that can be maintained and stay clean.
- Safe to open to delegated agents: they read a project's store, record the friction they hit, and use the
  propose and review flow.
- For open-source repositories the store stays local; nothing is published with the repository for now.

## Context and scope

Facts at the grounding commit that this record builds on:

- Named backends are shipped. `[[backends]]` and `[packs.<name>].backend` are parsed, and boot builds one runtime per
  assigned backend (ADR-028 Amendment A4; `crates/khive-runtime/src/engine_config.rs` lines 555-663;
  `crates/kkernel/src/cli.rs` lines 954-1035).
- A pack is bound to one runtime when it is built: `KgPack { runtime }` (`crates/khive-pack-kg/src/pack.rs` lines
  70-72), constructed by `factory.create_install(runtime)` (`crates/khive-runtime/src/pack/loading.rs` lines 485-489).
- `search` is answered through a substrate coordinator attached to the server, not to the kg pack
  (`KhiveMcpServer::with_coordinator`, `crates/khive-mcp/src/server.rs` line 362), over the registry of configured
  backends. A coordinator over one runtime exists (`SubstrateCoordinator::single`,
  `crates/kkernel/src/coordinator/service.rs` line 691). Fusion of ranked lists is by rank (`rrf_fuse`,
  `crates/khive-runtime/src/retrieval.rs` line 1703).
- Vector tables are per database file and per model, created on first use (`vec_<model>` with `namespace`, `kind`,
  `field` columns; `crates/khive-db/src/backend.rs` lines 1163-1176). A pack runtime can opt out of embedding
  (`PackConfig.no_embed`, `engine_config.rs` lines 652-662).
- Code maps are dedicated files read by registered name through an operator registry with load-time checks and a
  per-open identity fence (ADR-139; `CodeMapConfig`, `engine_config.rs` lines 608-628).
- Proposals: `propose`, `review` and `withdraw` (ADR-046), and atomic change-set apply, `apply_changeset` (ADR-099),
  are kg verbs (`crates/khive-pack-kg/src/handler_defs.rs` lines 169, 1439, 1506, 1538). Repository history is
  digested by `git.digest` and `git.ingest_cursor` (`crates/khive-pack-git/src/vocab.rs` lines 85, 107).
- The kg note kinds are `observation`, `insight`, `question`, `decision`, `reference` and `head`
  (`crates/khive-pack-kg/src/vocab.rs` lines 124-130). There is no `friction` kind.
- No transport dispatches as a verified actor. `dispatch_as` exists (`crates/khive-runtime/src/pack/dispatch.rs`
  line 1451), but on stdio and daemon dispatch the actor is the attribution the caller supplies (ADR-225, Context).
  `propose`, `review` and `withdraw` take their actor from the request token
  (`crates/khive-pack-kg/src/handlers/proposal.rs` lines 254, 351, 492), which under `dispatch_as` is the verified
  actor; the self-approval check compares that actor with the proposer and exempts `local` (line 399).
- The tailnet transport of ADR-137 maps identity per node (ADR-137, "Transport identity and actor mapping") and is
  not built: `khive-wire-protocol` leaves the transport out (`crates/khive-wire-protocol/src/lib.rs` line 272).

What does not exist: a registry of projects; routing of a request to a project's store; a channel that holds a caller
to named projects and a role; an ingress that dispatches as a verified actor; a `friction` note kind; a full-store
text dump; a lint over a project graph.

Scope: the project registry and store, the projects pack, project bindings and the store-side ingress they arrive
through. The computer that runs a delegated agent is specified outside this repository (ADR-220, Context and scope);
this record states only what the store requires of it.

## Decision

### 1. A project is a repository, and its store is one file outside any working tree

A project is a registered `name` and the repository it describes. Its store is one SQLite file under an
operator-declared `project_root`, never inside a working tree: a worktree copy would mint a second store, a `git add`
could publish it, and a process working in the repository must not be able to replace it. All clones and worktrees of
one repository share the one store.

The registry is daemon configuration, on the ADR-139 pattern. A scalar `project_root` bounds where store files may
live, and `[[projects]]` entries carry:

| Key              | Type                                   | Meaning                                                                  |
| ---------------- | -------------------------------------- | ------------------------------------------------------------------------ |
| `name`           | string, unique                         | The project name callers use.                                            |
| `path`           | absolute path inside `project_root`    | The store file.                                                          |
| `repo`           | string                                 | The forge slug of the repository.                                        |
| `visibility`     | `public` or `private`                  | Governs `text_export` (Decision 6).                                      |
| `canonical_repo` | absolute path                          | One local clone or bare mirror; the only tree `lint` reads.              |
| `default_ref`    | string                                 | The ref `lint` resolves against, for example `refs/remotes/origin/main`. |
| `maintainers`    | array of actor ids, non-empty          | Who holds the maintainer role (Decision 4).                              |
| `code_map`       | string, optional                       | A registered ADR-139 map name (Decision 7).                              |
| `embed`          | boolean                                | Whether the store embeds (Decision 8).                                   |
| `text_export`    | `none`, `local:<dir>` or `repo:<path>` | Where `export` writes (Decision 6). Default `none`.                      |

No verb creates, changes or removes an entry, and no verb takes a store path. ADR-139's load-time checks apply to each
entry unchanged: duplicate names, relative paths, URI syntax, symlinks, non-regular files, a path outside
`project_root` by whole path components, and a file whose identity matches the main store or any of its companion
files are each rejected and logged, without aborting the load of other entries. Unlike a code map, a project store
that does not yet exist is created at load, empty and at the current schema, inside `project_root`. Every open of a
project store goes through ADR-139's per-open identity fence, and each registration carries a generation that cursors
and bindings fold in.

The daemon is the only process that opens a project store. No other process, maintainer or agent, opens the file.

### 2. What a project store holds

Three layers, distinguished by a `layer` property set at write time and never changed by a contributor:

- **Curated.** Entities and edges for the repository's own things (components, ADRs and specs as `document`, concepts,
  services) and `decision`, `insight` and `reference` notes. Changed only by a maintainer write or an approved
  proposal.
- **Machine.** What tools write: `git.digest` notes and code findings. Excluded from default reads, and never linted for
  path existence, since history points at deleted paths by nature.
- **Inbox.** What contributors write: `friction`, `observation` and `question` notes, each with an `inbox_state`
  (Decision 5), a dedup key and an age.

Proposals, review events and the event log of all three live in the same file.

The `layer` property is written only by the projects pack, never by a caller: a `layer` or `inbox_state` key in the
properties of a `create`, `update`, `propose` or `apply_changeset` under `project` is refused with `invalid_params`.
No kg verb takes a note's lifecycle status from a caller: `list` and `search` read it as the `note_status` selector,
and `update` has no status parameter. The pack sets `layer` on every write path, together with the note lifecycle
status the kg handlers already store:

| Write path                                                       | `layer`   | Note lifecycle status |
| ---------------------------------------------------------------- | --------- | --------------------- |
| maintainer `create` and `apply_changeset`                        | `curated` | `active`              |
| an approved proposal, stamped at `propose` and applied as stored | `curated` | `active`              |
| maintainer `update`, `merge`, `delete`, `restore`                | unchanged | unchanged             |
| `projects.note`                                                  | `inbox`   | `active`              |
| `projects.triage`                                                | unchanged | `archived`            |
| `projects.digest`                                                | `machine` | `archived`            |

Default reads leave out the machine layer and triaged notes through that lifecycle status, with no new filter in the
handlers: `list` and `search` select `active` notes unless the caller passes `note_status`
(`crates/khive-pack-kg/src/handlers/note_list.rs` lines 79 and 181; `crates/khive-pack-kg/src/handlers/search.rs` line
364). On those two verbs `note_status="archived"` or `"any"` returns them. The machine layer alone is
`search(project="<name>", note_status="archived", properties={"layer": "machine"})`; `properties` without
`note_status` returns no machine note, because every machine note is stored `archived`. `get` by id returns any live
record. `neighbors`, `traverse` and `context` follow edges and apply no lifecycle default, so they return machine-layer
and triaged notes an edge reaches; every row carries its `layer`, which is how a caller tells the layers apart there.

`projects.digest` runs the git pack's digest handler against the project runtime with the store's anchor as its
`project` argument. The handler writes through the kg verbs it dispatches, and these are all its records (line numbers
at main `22f72f08`, in `crates/khive-pack-git/src`):

- Notes. One `commit` note per commit (`ingest/commit_ingest.rs` line 535, a dispatched `create`) and one
  `pull_request` or `issue` note per GitHub record (`ingest.rs` line 547). Each carries `layer` `machine` and is stored
  `archived`, so a default `list` or `search` leaves it out.
- Edges. `annotates` edges from each commit note to the project anchor, to the code module entities whose paths it
  touched, to the ADR `document` entities under `docs/adr/` and to the pull request note that merged it (the
  `annotates` list of the `create` at line 535, and `runtime.link_many` at lines 487 and 648 for a commit already
  stored); `precedes` edges from parent to child commit notes (line 677); and `annotates` edges between GitHub notes
  that mention each other (`ingest.rs` line 1140). An edge has no lifecycle status and no `layer`. `list` and `search`
  return records, not edges, so no default read returns one; `neighbors`, `traverse` and `context` follow them, and
  the record at the far end carries its `layer`.
- No entity. Given a `project` argument the handler resolves that id and refuses when it does not resolve
  (`handlers.rs` lines 278-295); the path that creates a `project` entity when none resolves (line 551) and patches
  an existing anchor's `repo_slug` and `repo_url` (lines 478 and 523) runs only without one. The anchor is the store's
  own, created at registration in the curated layer. An entity has no lifecycle status, so a default `list` or
  `search` would return one the digest made; under `projects.digest` it makes none.
- Cursor checkpoints. Rows of the git pack's own table (`ingest/commit_history.rs` lines 270 and 408), not graph
  records; no kg read returns them.

The changes this record makes to another pack's handlers are two internal options on the kg side, neither on a verb
surface and both set only by the projects pack. `create` gains one, set while `projects.digest` runs, that stores the
note `archived`; the projects pack's registry view stamps `layer` `machine` on each `create` the digest dispatches.
`update` gains one, set only by `projects.triage`, that writes an existing note's lifecycle status `archived` in the
same write as its properties.

A project store never holds memory, tasks, messages, brain profiles, sessions, knowledge domains or tool grants.

Cross-project relations live in the main store: one `project` entity per registered project, and the edges between
them. A record in one project that points into another is a `reference` note carrying `project:<name>/<full id>`;
there are no edges across files. `lint` reports a reference whose target is gone (Decision 6).

### 3. The verb surface: a `project` selector on the graph verbs

The server builds one kg install per registered project at boot, by the same `factory.create_install(runtime)`
that builds the main kg install, over the project's runtime, and the projects pack reads them. A request carrying `project="<name>"` on a project-capable
verb is dispatched to that install before any handler runs. The handler code is the code that serves the main store,
so a project read returns the fields a main-store read returns.

The project-capable verbs are this closed list, held as one constant in the projects pack, in three groups by the role
each needs (Decision 4):

- Reads, reader and up: `get`, `list`, `search`, `resolve`, `neighbors`, `traverse`, `context`, `code.list`,
  `code.search`, `code.deps`.
- Proposal verbs: `propose` and `withdraw`, contributor and up; `review`, maintainer only.
- Graph writes, maintainer only: `create`, `update`, `link`, `delete`, `restore`, `merge` and `apply_changeset`.
  `apply_changeset` is the filling path of Decision 9: many records in one atomic unit. A `merge` of two records that
  carry different layers is refused, so no write moves a record across layers.

Machine-layer writes do not go through the selector. `git.digest` and `git.ingest_cursor` already take a `project`
argument, the id of a repository anchor entity, so a selector argument of the same name on them would be ambiguous. The
pack's own verbs `projects.digest(project, source)` and `projects.ingest_cursor(project, source_kind)`, maintainer only,
run those two handlers over the project's runtime, with the project's own anchor entity in its store as the anchor.
`code.ingest` is not project-capable either: it builds a dedicated map file (ADR-139), which the entry names by
`code_map` (Decision 7).

Left out of the list, and so refused under `project` by the first rule below:

- `count` and `stats` aggregate across every layer and lifecycle status; `projects.describe` is the counting surface
  for a project, and it reports per layer.
- `query` takes GQL or SPARQL patterns, for which this record states no layer default; it stays out until an
  amendment says what a project query reads.
- `schema`, `verbs` and `whoami` describe the server and the caller, not a store, and are answered without `project`.
- `scan`, `db_diagnostics`, `kg.proposal_cleanup` and the `stream.*` verbs are maintenance and event-stream surfaces
  outside the three layers; a project store is maintained by `projects.lint`, `projects.export` and `projects.rebuild`.

Rules:

- `project` on any verb outside the list is refused with `invalid_params` naming the list; it is never ignored. A verb
  added to the kg pack later is refused under `project` until the list names it.
- A request without `project` is answered by the main store as today. Nothing fans out into project stores unless the
  caller names them.
- `search` on a project is answered by a coordinator over that project's runtime alone, built when the entry
  registers, never by the server's main coordinator. `search` alone also takes `projects=[...]`, two to eight names:
  one coordinator over those runtimes answers, the ranked lists are fused by rank, and each hit names its `project`.
  Scores from different files are not compared: FTS5 ranks carry per-file term statistics.
- `code.list`, `code.search` and `code.deps` under `project` resolve only the entry's `code_map` (Decision 7), and are
  refused when the entry names none.

The pack's own verbs:

| Verb                     | Role        | What it does                                                                                     |
| ------------------------ | ----------- | ------------------------------------------------------------------------------------------------ |
| `projects.list`          | reader      | The entries the caller may see: name, repo, visibility, schema version.                          |
| `projects.describe`      | reader      | One entry with counts per layer, open proposals, open inbox notes and the oldest open inbox age. |
| `projects.note`          | contributor | Writes an inbox note (Decision 5).                                                               |
| `projects.triage`        | maintainer  | Sets an inbox note's `inbox_state` and archives it, with `issue` and `reason` (Decision 5).      |
| `projects.lint`          | maintainer  | Decision 6.                                                                                      |
| `projects.export`        | maintainer  | Decision 6.                                                                                      |
| `projects.rebuild`       | maintainer  | Decision 6.                                                                                      |
| `projects.bind`          | maintainer  | Mints a binding (Decision 4).                                                                    |
| `projects.unbind`        | maintainer  | Revokes a binding.                                                                               |
| `projects.digest`        | maintainer  | Runs `git.digest` over the project's runtime into the machine layer.                             |
| `projects.ingest_cursor` | maintainer  | Runs `git.ingest_cursor` over the project's runtime.                                             |

### 4. Roles and bindings

| Role        | Held by                               | Verbs                                                                              |
| ----------- | ------------------------------------- | ---------------------------------------------------------------------------------- |
| reader      | a binding                             | the reads of Decision 3, `projects.list`, `projects.describe`                      |
| contributor | a binding                             | the reader's, plus `projects.note`, `propose`, and `withdraw` of its own proposals |
| maintainer  | an actor in the entry's `maintainers` | every verb of Decision 3                                                           |

The maintainer role is held on the ordinary local channel, under the same trust the main store has there today. The
reader and contributor roles exist only on bindings, and a binding never carries the maintainer role, so `review`,
`create`, `update` and `link` are never reachable on a binding.

A binding is minted by `projects.bind(projects, role, actor, node, expires_at)` and returned as an opaque id. `node`
names the computer whose per-node credential the binding's requests must arrive under. It records
`(projects, role, actor, node, expires_at, generation)` in the main store; `projects.unbind` revokes it at once.

`projects.bind` refuses, at mint and with `invalid_params`, an actor that is empty or whitespace only and the actor
`local`. `local` is the identity of every anonymous caller on the local channel: the self-approval check exempts it
(`crates/khive-pack-kg/src/handlers/proposal.rs` line 399), and withdraw admits the original proposer by name (line
518). On an entry that lists `local` among its maintainers, as a single-operator setup does, a contributor bound as
`local` would be the same proposer as the maintainer: each could withdraw the other's proposals, and a contributor's
proposal would read as the maintainer's own.

A request on a binding arrives through the binding ingress:

- The ingress authenticates the calling computer by a per-node credential, resolved by reference at call time as the
  git write surface resolves its credentials (ADR-220, Context), and revocable per node. Each credential is registered
  in the daemon configuration under one node name, and the authenticated node is that name, read on the server; no
  request or frame field names it. `projects.bind` refuses with `invalid_params` a `node` that names no registered
  credential.
- The request carries the binding id and the actor the computer authenticated. The ingress refuses the request when
  the binding is unknown, revoked, expired or of an older registration generation, when the node whose credential
  authenticated the request is not the binding's `node`, or when the asserted actor is not the binding's actor. Each
  of these refusals is a permission denial with one reason, `binding refused`, so a caller learns nothing about
  another node's bindings from the reply; the ingress logs which check failed.
- An admitted operation runs through `dispatch_as` with that actor as a verified actor. Its project is the binding's:
  an operation naming no project gets the bound project when exactly one is bound, and an operation naming a project
  outside the binding is refused with a scope error. Every name in a `search`'s `projects=[...]` is checked against
  the binding, and one name outside it refuses the whole operation with that scope error. Any `node`, `namespace`,
  `actor` or `visible_namespaces` in the request is refused, as ADR-137 refuses frame-carried identity.
- Each parsed operation is checked against the role's verbs before dispatch, on the single, parallel and chain paths
  alike, and a refusal names the role. A memory, comm, gtd or any other verb outside the role is refused.

A contributor never changes the curated layer. Its proposals may only add an entity, an edge, or a note of a kind other
than `decision`; a proposal that updates, merges, supersedes or retires, or adds a `decision`, is refused. Quotas hold
per actor per project: open inbox notes, open proposals, and bytes per write. A write past a quota is refused, naming
the quota.

**Relation to ADR-225.** This record does not depend on it. Through `dispatch_as`, a contributor's `propose` and
`withdraw` already take the bound actor as proposer and withdrawer, because those handlers read the request token; a
contributor cannot approve anything, because `review` is outside every binding's verbs; and the maintainer reviews on
the local channel. If ADR-225 is accepted as it stands, its `proposer_verified` value marks which proposals came
through a binding, and a daemon serving project stores keeps `review_requires_verified_actor` off: with it on, the
maintainer's reviews on the local channel are refused (ADR-225, Consequences).

The store side is half of containment. The other half is the agent's environment: the main store, the daemon
configuration and `project_root` must not be reachable from it as files. A process run by the same operating-system
user beside the stores is not contained by any rule here. The evidence a maintainer reads before trusting a binding is
the binding as `projects.describe` reports it and a failed direct open of the main store path from inside the agent's
environment.

### 5. Friction

`friction` is an inbox note kind the pack adds. Properties: `surface`, `command` or `path`, `error` verbatim, `cost`,
`repo_sha`, `inbox_state`, `issue`, `count`, and a dedup key of `surface` plus the normalised `error`. `error` and
`command` are note properties and pass the secret gate as every note's properties do
(`check_note_fields_at`, `crates/khive-runtime/src/operations.rs` line 926): a friction note whose text carries a
credential shape is refused, and the contributor writes it again with the value masked. The gate covers the note's
content, name and every property, and `projects.note` runs it before the dedup lookup, so a write that only raises
`count` passes it too.

Three fields are kept apart. The note lifecycle status (`active`, `archived`) is the kg column Decision 2 sets, and no
caller writes it under `project`. `inbox_state` is the pack's own property on every inbox note: on a `friction` note
`open`, `filed`, `fixed` or `dismissed`, and on an `observation` or `question` note `open`, `answered` or
`dismissed`. `projects.note` writes `open`. `projects.triage(project, note, inbox_state, issue?, reason)` takes an
inbox note in one of two states. On an open note it writes `inbox_state` to one of that kind's values other than
`open`, with `issue` and `reason`, and in the same write sets the lifecycle status `archived` (Decision 2's `update`
option). On a `filed` friction note, already archived, it writes `fixed` or `dismissed` with `reason` and leaves the
status `archived`. Any other note, and any other target value, is refused with `invalid_params` naming the note's
`inbox_state`; `fixed`, `dismissed` and `answered` are final. Nothing else writes either field on an inbox note: the
key refusal of Decision 2 covers `inbox_state`, and no verb surface writes the lifecycle status.

An open inbox note is one whose `layer` is `inbox` and whose lifecycle status is `active`, which is the same set as
`inbox_state` = `open`: only `projects.triage` moves either, and every move it makes out of `open` also archives the
note. Its other move, from `filed`, changes `inbox_state` alone on a note already archived. `projects.describe`
counts that set per kind and reports its oldest age. A second `projects.note` with the same key raises `count` on the
open note with that key and records the writer and time; it does not add a note, and with no open note of that key it
adds one. A project's open friction list is `list(project="<name>", kind="friction")`, which selects `active` notes.

### 6. Clean and maintainable

- **Inbox hygiene.** A triaged note leaves default reads. Each project has a cap on open inbox notes per kind; past it,
  `projects.note` of that kind is refused until notes are triaged.
- **Lint.** `projects.lint(project)` resolves only against `canonical_repo` at `default_ref`, never a working tree, and
  changes nothing. It reports curated entities with no edge, duplicate names, curated and open inbox records citing a
  path or commit absent at the ref, `document` entities whose file is gone, cross-project references whose target is
  gone, decisions superseded without the edge, and proposals and inbox notes open past a bound. It prints the
  population it scanned per rule, and a scan of zero rows is reported as such.
- **Export.** `projects.export(project)` writes every table of the store, proposals, review events and cursors included,
  with ids and timestamps kept, in a deterministic order and number format. It is its own dump format: a change-set
  stream cannot carry proposals, review events or cursors.
- **Rebuild.** `projects.rebuild(project, from)` builds a new store file from a dump and swaps it in under the daemon's
  lock. It reads a dump from the entry's local export directory or from `canonical_repo` at a named commit, never from a
  working tree. `projects.export` records each dump's digest, with the project, the registration generation and the
  time, in the main store. `projects.rebuild` computes the digest of the dump it reads and refuses, naming that
  digest, a dump whose digest is not the latest export that project recorded, before it builds anything. An older
  recorded export is refused naming the latest's digest and time, so a rebuild cannot bring back a record deleted
  before the latest export. A rebuild does not change the registration, so its generation and
  the bindings minted under it stay as they are. A dump carries the
  layers, lifecycle statuses, proposals and review events, so text edited in a repository cannot become curated rows
  or review events. Text committed in a repository is therefore history and a recovery point; editing it in a pull
  request changes nothing in the live store.
- **Where text goes.** `text_export = "local:<dir>"` is refused at load when the real path of `<dir>` lies inside any
  registered `canonical_repo` or any working tree of one. `text_export = "repo:<path>"` on an entry with
  `visibility = "public"` is refused at load.
- **Schema.** Migrations run on project stores as on the main store. A store behind the binary's schema is refused for
  writes, naming the migration.

### 7. The code map stays its own file

A project's code map is an ADR-139 map, registered under `[[code_maps]]` and named by the entry's `code_map`. It is not
folded into the project store: an exhaustive symbol graph stays out of the curated store (ADR-085, D6.1), and the map
keeps its own fence and its rebuild from source.

### 8. Vectors: a per-entry switch whose default a measurement sets

A project store needs no new vector storage: its `vec_<model>` tables live in its own file. The entry's `embed` key
turns embedding on or off for that store, as `no_embed` does for a pack runtime. Until acceptance arm 10 has run,
`embed` has no default and every entry states it. The arm's result sets the default in an amendment to this record
before the first project is filled.

### 9. Filling a store

Per project, by a maintainer: `code.ingest` for the map; `projects.digest` into the machine layer; ADRs, specs and
design documents as `document` entities with status and supersession edges; then each main-store row that describes
the repository is written again into the project store, and the old row is marked superseded with a `reference` to
the new one. No tool moves rows between files: a moved row would carry edges that point at main-store records. From
then on, new repository knowledge is written to the project store.

### Order of work

1. Registry, per-project installs and coordinators, maintainer reads and writes, `projects.list` and
   `projects.describe`. Arms 1, 3 and 9.
2. The binding ingress and reader bindings. Arm 2.
3. Contributor writes, friction, proposals, triage, quotas, `projects.digest` and `projects.ingest_cursor`. Arms 4, 5
   and 12.
4. Export, rebuild and lint. Arms 6 to 8.
5. Arm 10 and the `embed` amendment, then filling.

## Costs of one file per project

- N stores to migrate at every schema change, and N files to back up.
- Cross-project search is fused by rank, so a strong hit in one project and a weak one in another are not told apart by
  score.
- Relations across projects are `reference` notes resolved by `lint`, not edges the graph verbs traverse.
- One open handle, one kg install and one coordinator per registered project for the daemon's lifetime.

What it buys: a project can be exported, rebuilt, archived or dropped without touching any other, and a query bug in
one project's scope cannot return another project's rows, because the rows are not in the file. A `reference` note in
one project carries another project's name and a record id by design; what cannot cross is the rows, not the ids a
maintainer writes.

## Options considered

- **Verb surface: `projects.*` read and write verbs.** Rejected: a second surface beside the graph verbs, whose fields
  and refusals drift from theirs. The selector reuses the handlers, and a binding's verb list is needed either way.
- **Verb surface: a `project` parameter added to each handler.** Rejected: every handler would have to honour it, and
  one that did not would answer from the main store. Selecting the install before dispatch leaves no handler to forget.
- **One store with a namespace per project.** Rejected: the direction asks for one database per repository.
- **Code map folded into the project store.** Rejected for the reasons in Decision 7.
- **A port per agent with a one-time credential.** Rejected: it needs a new listener, credential minting and custody,
  and a bind outside the tailnet needs its own transport-security record (ADR-137, Decision). The computer already
  authenticates each caller by its own key.
- **ADR-137 tailnet mapping as the binding.** Rejected: a mapping is per node ("one mapped node is one enforced trust
  boundary"), and two agents on one computer are one node.

## Consequences

- The computer that forwards a binding's requests is the trust root for every actor it asserts. Its credential is per
  node and revocable, and a binding admits only its own node and its own actor, so a compromised node reaches only the
  bindings minted for that node, whatever binding ids it learns.
- Until the binding ingress exists, project stores are maintainer-only.
- The main store gains one `project` entity per registered project, the binding records and the export digest records
  of Decision 6; it holds no project rows.
- Nothing in this record publishes a project store or its text with a repository.

## Acceptance

Each arm names its must-fail control, stated before the run.

1. Registry. An entry outside `project_root`, a symlinked file, a duplicate name and an entry whose file is the main
   store are each rejected at load and logged, and a valid entry lists. Control: compare paths by string prefix; an
   entry at a sibling directory sharing the root's prefix is accepted and the arm goes red.
2. Reader binding for project A. A read on A answers; a read naming B is refused with a scope error; a memory, comm and
   gtd verb are each refused naming the role; a known main-store id that the main channel returns is not found on the
   binding; a request carrying another actor than the binding's is refused; `search` with `projects=[A, B]` under the
   binding for A is refused with the scope error and returns no hit from A; node B presenting node A's binding id and
   the binding's actor is refused as a permission denial with the same reason as an unknown binding id; a request
   from node B carrying a `node` field naming A is refused; `projects.bind` naming an unregistered node is refused.
   Node control: drop the node check; node B's request is admitted and the arm goes red. Search control: a string
   that only one
   main-store record holds is found by `search` on the main channel and is not found by `search` on the binding. From
   inside the agent's environment a direct open of the main store path and of B's store path fails. Control: answer the
   binding's `search` with the server's main coordinator; the search control finds the main-store record and the arm
   goes red.
3. Read parity. A record a maintainer wrote to project A is returned by `get` and `search` with the same fields the
   graph verbs return for the same record written to the main store, and a main-store `get` of its id finds nothing.
   Control: build project A's install over the main runtime; the record written under `project="A"` is returned by the
   main-store `get`, and the arm goes red.
4. Contributor. A friction note lands with the binding's actor whatever actor the request names; the same friction
   twice leaves one note with `count` 2; a proposal containing an update, a merge, a supersede or a `decision` note is
   refused; a withdraw of another actor's proposal is refused; the write past each quota is refused naming the quota.
   Control: take the actor from the request's attribution; the first part goes red.
5. Proposal. A contributor proposes an entity and an edge; before review the curated layer does not show them; a
   maintainer approves on the local channel and both appear, with the proposal id on their creation events; a `review`
   on the contributor's binding is refused by the role check, and the refusal names the role. Control: drop the role
   check; the `review` reaches the handler, is refused there as a self-approval, the refusal no longer names the role,
   and the last part goes red.
6. Export and rebuild. A store rebuilt from its export equals the original row by row and event by event, ids and
   timestamps included. A dump with one byte changed after export, read from `canonical_repo` at a commit that holds
   it, is refused naming its digest, and the live store is unchanged; an earlier recorded export of the same project
   is refused naming the latest export's digest. Control: drop one table from the export writer;
   the comparison names the table. Digest control: skip the digest check; the edited dump rebuilds and the arm goes
   red.
7. Public guard. `repo:` on a public entry is refused at load; `local:` inside a working tree, directly or through a
   symlink, is refused. Control: `repo:` on a private entry loads.
8. Lint. One fixture per rule of Decision 6, each reported, against a working tree that differs from `default_ref`
   (the ref's answer wins); a clean store reports zero and prints its population; machine-layer notes citing deleted
   paths are not reported. Control: resolve against the working tree; the ref-wins fixture goes red.
9. Selector. A test walks the kg pack's registered handler table and, for every verb the project-capable list does not
   name, sends it with `project` and expects `invalid_params` naming the list, so a verb added to the pack later is
   covered without editing the test. A request without `project` reads the main store; `projects=[A, B]` on `search`
   returns hits from both, each naming its project; `projects` on any other verb is refused. Control: ignore `project`
   on an unlisted verb; the walk goes red.
10. Vectors. A labelled query set of 60 queries, 20 in each of three corpus slices (ADR documents, `git.digest` notes,
    friction and observation notes), with relevance graded 0 to 2 over the pooled top 20 results of both arms. Text-only
    retrieval and hybrid retrieval fused by rank are compared by recall@10 and nDCG@10, reported per slice. The result
    sets the `embed` default. Control: run the hybrid arm with its vector list empty; it equals the text-only arm.
11. Mint guard. `projects.bind` with the actor `local` is refused with `invalid_params`, and so is `projects.bind`
    with an empty actor and with an actor of whitespace only; a binding for a named actor mints. Control: drop the mint
    check, on an entry listing `local` among its maintainers; a contributor bound as `local` withdraws a proposal the
    maintainer made on the local channel, and the arm goes red.
12. Layers. On project A, a default `search` and a default `list` return no machine-layer note and no triaged note;
    with `note_status="any"` they return both;
    `search(project="A", note_status="archived", properties={"layer": "machine"})` returns only `projects.digest`
    notes, and the same call without `note_status` returns none; a `layer` or `inbox_state` key in the properties of
    `create`, `update`, `propose` and `apply_changeset` is refused; a `merge` of a curated entity with an inbox record
    is refused; `neighbors` of the project anchor returns a digest note, and that row carries `layer` = `machine`.
    Triage: an open friction note triaged `filed` leaves default reads and keeps `inbox_state` `filed`; triaged again
    to `fixed` it stays archived; a `fixed` note triaged again, and an open note triaged `open`, are each refused.
    Control: drop the archived status from kg `create`'s internal option; the default `search` returns a digest note
    and the arm goes red. Triage control: drop the status write from kg `update`'s internal option; the default
    `list` returns the triaged note and the arm goes red.

## Open questions

These questions stay open in this record. None is settled in code first: step 2 of the order of work waits on the
first, contributor bindings name one project until the second is answered here, and each of the others names the step
that waits on it.

- The wire shape of the binding ingress, and how the computer presents the binding id and the asserted actor: the
  computer is specified outside this repository, and the ingress contract is settled with it before step 2.
- Whether a contributor binding may name several projects, or only a reader binding.
- What an operation that names no project gets on the binding ingress when the binding names several projects.
  Decision 4 covers exactly one bound project, and the rule that a request without `project` is answered by the main
  store (Decision 3) does not say whether it holds on that ingress. Step 2 waits on it.
- Whether a `merge` of two inbox notes is refused, or which `inbox_state` and lifecycle status the survivor keeps.
  Decision 3 refuses a merge only across layers, and a merge folds the loser's properties into the survivor under the
  caller's strategy, so it can write `inbox_state`, which Decision 5 leaves to `projects.triage` alone. Step 3 waits
  on it.
- How text that a contributor, or the author of a digested commit or issue, wrote is marked when it reaches another
  agent: `neighbors`, `traverse` and `context` return machine and inbox rows with their `layer` and nothing more.
  Whether those reads also carry the writer, and mark the text as data, is part of step 3's read contract.
- What a rebuild does to the writes made after the latest export. It builds from that dump, so every later write,
  triage and review events included, is absent from the rebuilt store. Whether `projects.rebuild` refuses while such
  writes exist, exports first, or names what it drops is settled before step 4.
