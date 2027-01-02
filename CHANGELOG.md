# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Git

- `git.pr_comment` posts a conversation comment on an open, closed or merged pull request.
  An optional head check applies to the read before publication. A lost or unverifiable
  response leaves the outcome unknown (#7897).
- `git.check_rerun` and `git.check_cancel` request a rerun or cancellation of the workflow
  behind a pull request check. The result reports the observed attempt and status after
  the platform accepts the request (#7892).

### Forms and operations

- Operation reads and writes that need a pinned definition read it in the caller's read scope;
  they refuse `definition_missing` without disclosing the namespace when it is outside that
  scope. `operation.record` gives this refusal before `operation_not_in_write_namespace`, and
  `operation.conform` before `type_not_found` and `proposal_unknown`. The newly declared verbs
  select operations only in a named namespace (#7660).
- `operation.conform` with a named namespace selects an operation only in that namespace;
  its pinned and candidate definitions still use the caller's read scope (#7660).
- `operation.resolve` searches the caller's read scope for a type even when a namespace is named;
  if the same type appears in more than one readable namespace, name `type_namespace` (#7660).
- **An operation opened with no type can be typed later.** `operation.record` takes a `typing`
  item `{type, version, type_namespace?}`, alone in its call, naming a published version approved
  in the operation's namespace. From it on the operation is read as an operation of that version,
  and its earlier records are placed on the version at each read without being rewritten: an
  earlier act that fits no step is left out of the frontier and listed by `conform`. Later items
  are a typed operation's, and an earlier binding counts as bound to the slot it is read in. A
  version not approved there, a typing item beside other items, and a second typing record are
  refused. The header `operation.get` and `operation.list` give names the bound version as `type`,
  with `typed_by`, the sequence of the typing record (#7237).
- **A form subject decided `not_this_type` no longer leaves its lines waiting.** After
  `operation.decide` records `not_this_type` for a subject, the typed frontier counts that
  subject's lines in a new `lines_not_asked.not_this_type` count instead of
  `lines_waiting.subject_unresolved`. They give no item and no `document_missing`, and a `one_of`
  group is owed through its other members only. A later decision naming the subject with a slot
  makes its lines owed again. `lines_not_asked` now always carries the `not_this_type` key, on an
  untyped frontier as 0 (#7758).
- **`operation.facts` reads the facts an operation holds.** For each field and identity, or the
  operation, it gives the last fact record in the order the frontier applies records, as of
  `as_of` under `basis`, with the record's sequence, caller key, change key, observed time,
  recording actor, and `superseded_by`, the record that supersedes it. Fields are reported as
  recorded, so an alias is not folded into its field (#7758).
- **A form rule premise can test a yes/no answer.** A leaf on a boolean field may give `value` as
  JSON `true` or `false`, in `depends_on` and in `when` alike, with or without `subject`. It holds
  only when an accepted answer for the field is that boolean: no answer, a true answer for a false
  leaf, and the text `"false"` (listed under `unresolved_answers`) leave it false. A JSON boolean on
  a field of another type, and a text value on a boolean field, are refused with nothing written.
  A leaf whose wording waits keeps its boolean and binds when the wording is decided as a boolean
  field; decided as another type, the load warns and the rule stays unchecked. An export holding
  such a leaf selects `khive.forms/7`, and `forms.replay` refuses one in an earlier format
  (ADR-223 Amendment 14, #7758).
- **`forms.neighbourhood` names the revisions of a form ID loaded at several.** A `node`, or an
  entry of `nodes`, giving a form ID loaded at more than one revision is refused with the
  revisions listed, as `forms.fields` refuses it, and is not read as a field or a term spelled the
  same. Before, it was refused as if no form, field or term had that name. A form ID loaded at one
  revision answers as before, and `form_id@revision` answers for each revision (#7784).
- **`forms.load` refuses a document member it does not know.** A top-level member of the document
  outside the format (`form_id`, `revision`, `title`, `printed_number`, `printed_edition`,
  `source`, `document_type`, `issuer`, `terms`, `purposes`, `subjects`, `fields`, `sections`,
  `items`, `rules`, `relations`, `constraints`) is refused by name with nothing written. Before,
  it was dropped unread, so a misspelt member was lost without a word (#7784).
- **A date field takes a calendar date.** `forms.check` reads an answer to a `date` field as a date
  only when it is an ISO 8601 calendar date written `YYYY-MM-DD` that exists in the proleptic
  Gregorian calendar, or a list of them. Any other answer, `next tuesday`, `2026-02-30`, a date
  with a time or with surrounding spaces among them, is listed under `unresolved_answers` as "a
  date field takes a date written YYYY-MM-DD" and leaves its line missing (#7784).
- **`forms.load` checks the source digest.** A document's `source.sha256` is taken only as 64
  hex digits, in either case as before; anything else is refused with the value quoted and nothing
  written. Before, any text was stored as the digest (#7784).
- **`operation.record` checks a document record's digest.** A `document` item's `digest` is taken
  only as `<algorithm>:<hex>`, the algorithm one of `sha256`, `sha384`, `sha512` and `blake3` and
  the hex that algorithm's full output, both in lowercase. Any other value, bare hex with no
  algorithm among them, is refused as `digest_shape` with the accepted algorithms named, and
  nothing is written. `operation.import_records` takes a record already held as it was written
  (#7784).
- **Operation refusals carry their code.** A refusal an `operation.*` verb gives now arrives with
  kind `invalid_input`, `code` set to the refusal's code (for example `operation_present`) and the
  same code in `details.refusal`, whether it is raised before the verb writes or inside the
  transaction that writes its records. Before, it arrived as kind `runtime_error` with no code, or,
  when raised inside that transaction, as kind `storage` with code `writer_task_request_failed`.
  The message text is unchanged (#7784).
- **A slot that declares a kind takes an identity of that kind alone.** `operation.open`,
  `operation.bind` and a binding item of `operation.record` refuse an identity of another kind as
  `slot_kind_mismatch`, naming the slot, its kind and the kind offered. Both kinds are read in the
  term lists of the namespace that publishes the type, so an alias of the slot's kind is taken. An
  identity of a kind no list holds is refused, since `operation.define` takes a slot kind only
  when a list holds it. A slot that declares no kind takes any identity, and a retried
  item the operation already holds replays as before. `operation.import_records` keeps a binding
  as written (#7784).
- **A version 1 proposed from traces declares the status words its operations recorded.**
  `operation.propose` puts every word an operation of the group observed in the candidate's
  `status_words`, so an operation of the published type takes the word the traced operations
  ended on, where it was refused as `unknown_status_word`. The candidate and its digest change for
  every group whose operations observed a word; a proposal made before this release keeps the
  candidate it holds (#7784).
- **`operation.list` takes `type` and `parent`, and `operation.traces` takes `identity`.** `type`
  selects the operations opened with that type id or typed by a typing record naming it, `parent`
  the operations opened under that operation, and `identity` on `traces` the operations where a
  binding record no record supersedes binds it, as `identity` on `list` already does. Each is
  applied in the store's query, so `traces` counts its 10,000-operation limit after it (#7784).
- **An operation's header carries `records` and `last_recorded_at`.** `operation.get` and
  `operation.list` give the number of records the operation holds, of every kind, and the latest
  recorded time among them, null when it holds none. Every record written adds one to `records`,
  and a replay writes nothing, so a job that re-reads only the operations that changed compares
  the two instead of calling `frontier` or `check` on each (#7784).
- **`operation.import_records` checks `opened_unapproved: false`.** An operation of a type that
  says an approval stood behind the version it was opened on is refused as
  `opened_unapproved_unproven` unless that version is approved in the namespace the call writes,
  as `operation.open` reads it. `true`, or no value, is taken as written.
- **A version published again keeps the time it takes effect from.** `operation.define` given an
  operation type version it already holds, with the same definition, lists it under
  `already_published` with the `effective_from` the store holds. Given an `effective_from` other
  than that one, it is refused as `version_conflict` with both times named and nothing written.
  Before, the version kept its time while nothing in the reply said which (#7784).
- **The order of acts on one document is read per document.** `operation.trace`,
  `operation.traces` and `operation.propose` compare an act only with the other acts on its own
  document, so a trace whose acts name many documents no longer costs a comparison per pair of
  elements, and `operation.propose` finds an act between two acts on one document from each act's
  successors rather than by scanning every pair. What they return is unchanged.
- **`operation.open` with no `version` opens the version in force.** `operation.define` and
  `operation.propose` take `effective_from`, the time from which a version may be in force; with
  none it is the time the version is published, and it is kept outside every digest. A version is
  in force at a time when its `effective_from` is at or before it and it is approved, or when it
  names no approvers and no earlier version of the type does. `open` takes the greatest version in
  force at `as_of`, and refuses `no_version_in_force` when there is none: `effective_from` decides
  only when a version starts, never which of two versions in force is taken.
  `as_of` defaults to the time of the call; `observed_at` never picks the version, so a back-dated
  open that wants the version of its day names `as_of`. Naming a version that is not approved is
  refused `version_unapproved` unless the call gives `unapproved: true`. The operation keeps the
  version it opened with and every later read uses it. The reply, `operation.get` and
  `operation.list` give `opened_unapproved` and the `as_of` the open resolved with, and records
  documents carry both.
  `operation.contract` takes `as_of` and gives `effective_from`, `effective_from_set` (who
  published the version, which set its `effective_from`, and when) and `in_force`. A version
  defined after an approved one is in force nowhere until it is approved, and counts an approval
  only for a role the newest approved earlier version also allows for that part. An approval held
  for an earlier version counts for a part only when the version it follows, or the newest approved
  version below it, read that approval for a part with the same digest (ADR-222 A44.6, #7758).
- **Trace reads give the order of acts on one document.** Two acts are on one document when both
  name the same document record by `document`. `operation.trace` gives each element
  `on_document_before`, the positions of the elements whose acts are on its act's document and
  were observed strictly earlier. `operation.traces` gives each group `on_document_order`, the
  pairs `{earlier, later, n, of}` of elements that occur once in every operation of the group, are
  on one document in every operation, and come in that order in every operation; a group of one
  operation gives none. Acts observed at the same time are unordered, and the trace key does not
  read this order, so no group changes. A version 1 that `operation.propose` reads from a group of
  two or more operations now places a step after the step the group's `on_document_order` puts
  directly before it, and that line's source names the pairs it read; a candidate from such a
  group can therefore differ from the one proposed before (ADR-222 Amendment 44, #7758).
- A stored `computed_from` source whose field id names no field is now refused as malformed:
  `forms.check` refuses the check with `computed_source_malformed`, naming the item, where it
  listed the source as missing under its bare id, and `forms.lint` reports the same code where it
  reported `computed_source_missing`. A read of the item still shows the stored entry, so the
  damaged source can be repaired (#7704).
- `forms.check` settles computed lines in dependency order, looking each source up once, where it
  rescanned the checked forms for every source on every pass; a long chain of computed lines no
  longer costs time quadratic in its length. The reply is unchanged (#7705).
- `forms.neighbourhood` tells a missing form from a form ID loaded at several revisions in its
  one form lookup, so a node name that names no form goes on to fields and terms without a second
  scan of the forms. Replies are unchanged (#7791).

### Knowledge graph

- A refused compound proposal now names how many steps it supplied and the one-step limit, also
  when the compound sits inside single-step wrappers. `propose`, the apply worker and the apply
  fallback give the same message (#7119).
- `get` accepts `fields`, a nonempty list of unique top-level field names, and returns only those
  fields of an entity, note or edge, always with the full `id` and `kind`; an absent optional
  value is null. Visibility checks run before the projection. Explicit null, unknown or nested
  names, `parse_content=true`, nonempty `hydrate`, and a projection of an event, proposal or
  pack-private record are refused. Omitting `fields` returns the full record as before (#7558).

### Storage

- **Postgres serves the `kg` pack's reads (ADR-228).** A `kkernel` built with the `postgres`
  feature serves a `[[backends]]` entry with `kind = "postgres"`; the feature is off by default,
  and a default build pulls in no Postgres crate. The backend's `[postgres.<name>]` table names
  `url_env`, the environment variable that holds the database URL, and `schema`, which qualifies
  every table, index, sequence and trigger; `root_cert_path` optionally names the trusted roots
  for `sslmode=verify-full`. The URL is never taken from the config file: a `url` key there is
  refused without its value being printed, and the URL's password and query values print as
  `***`. A pack routed there with `[packs.<pack>] backend = "<name>"` is served from that schema.
  Only `kg` is served so far, and only `get`, `neighbors`, `context`, `search` and `link`: its
  other verbs refuse by name, and routing any other pack to a Postgres backend fails at startup
  naming the pack (#7750, #7777).
- `search` on a Postgres backend reads the text index and vectors in the backend's schema. An
  entity search reads only entity documents and a note search only note documents, and the
  project's local SQLite files are not opened (#7697).
- A `search` on a Postgres backend sends each returned hit's body over the connection only as a
  window of at most `2 * snippet_chars + 2` characters around the match, and sends no body when
  `snippet_chars` is 0. The body is read only for the hits returned, after ranking and `top_k`.
  The snippet text is the same as before (#7826).
- `link` on a Postgres backend writes the edge to the backend's schema and records its event in the
  backend's event log, without opening the project's local SQLite files. It checks both endpoints
  and any deleted edge with the same endpoints and relation inside the transaction that writes the
  edge, so an endpoint deleted at the same moment cannot leave the new edge pointing at nothing
  (#7697).
- A read-write Postgres backend applies the migrations its schema lacks and takes the schema's
  writer claim, labelled `hostname:pid` and renewed while the process runs. A second read-write
  process waits up to one lease (60 seconds, plus a 5 second margin) and is then refused naming
  the holder. `read_only = true` runs no DDL, takes no claim and runs every transaction read-only,
  so it works under a database role with no write grant (#7750, #7777).
- Pack migrations apply under a role that is not a superuser, such as the owner role a managed
  Postgres service gives. The check that a pack migration wrote nothing outside its schema skips
  the six catalogs only a superuser can read and reads, for each, the catalog that records the
  same writes; any other catalog the role cannot read refuses the migration by name. Two writes
  are not seen this way: data written into a large object that already exists, and `ALTER ROLE`
  on a role the migrating role administers (#7777).
- Connections are pooled per connection settings, keep no session state, and prepare each
  statement unnamed inside its transaction, so the backend runs through a transaction-mode pooler
  such as PgBouncer (#7777).
- The charter, comm, gtd, knowledge, memory and operation packs carry Postgres migrations for
  their tables. Their verbs are not served from Postgres yet (#7750).
- `PostgresStore::create` creates a schema and opens it read-write, refusing with a conflict when
  the schema already exists, an empty one included. The refusal comes from inside the first
  migration's locked transaction, so nothing is created or migrated, and two concurrent creates
  give one store and one refusal.

### Server, configuration and CLI

- Inspect GitHub Actions runs with `git.runs`, see the jobs and timings for one attempt
  with `git.run_jobs`, and save a completed job's cleaned log with `git.job_log` (#6985).
- Project selectors and `projects.describe` report installation status only to that project's maintainers.
- **Changed: `kkernel exec --namespace <ns>` now routes the operations it runs.** Before, the
  flag set only the namespace the gate saw, and an operation that named no namespace still read
  and wrote `local`. Now every operation that names no `namespace` is sent with `namespace=<ns>`
  and reads and writes `<ns>`; an operation's own `namespace` wins, and `--namespace local` (the
  default) sends nothing (#7758). A verb whose own `namespace` argument scopes something other
  than storage, such as the brain binding verbs, receives it too.
- **Changed: `kkernel mcp` advertises the pack index by default.** With no
  `--catalog-verbosity`, the `request` tool description lists one row per pack with its verb
  count and the `verbs(pack=...)` call that lists its verbs, instead of every verb's description.
  The text before the catalog, `verbs`, `verb(help=true)` and dispatch are unchanged. Server
  constructors that take no verbosity still serve the full catalog.
- **Fixed: a message whose delivery-unknown hold could not be written leaves the outbox skip set
  once the hold is written.** Each outbox pass first retries the hold for every message it is
  skipping, before it reads the page of due messages. A message whose hold is now written, or was
  already written, leaves the set and is excluded by the store as a held row, so it no longer
  takes a place on the page. Nothing is sent again and the attempt count is unchanged (#7703).
- **Saved requests follow the daemon path.** `request(save_to=...)` forwards its
  operations when a daemon is configured and the bridge writes their JSONL reply.
  The daemon sends a saved reply in parts ending with a completion frame, so a
  saved result is not limited to one 8 MiB frame, and the file is published only
  after the complete reply arrives. The manifest's `served_by` says `daemon`
  or `local`. Strict mode refuses an unavailable daemon rather than dispatching
  locally. Destinations remain confined to `KHIVE_SAVE_TO_ROOT` (default
  `~/.khive/exports`) (#7606).

### Python client

- **`Khive` and `Khive.local` accept `visible_namespaces`.** The list is passed to the session
  for the local daemon connection, travels on each request frame and defaults to empty. An
  operation's own `namespace` argument is unchanged, and `HttpTransport` still omits the list and
  takes identity from the API key (#7784).
- **Added: the Python client reads operation facts, contracts and conformance.**
  `db.operation.facts`, `db.operation.contract` and `db.operation.conform` call the verbs of the
  same names; `list` filters headers by `type` and `parent`, `traces` filters by `identity`,
  `frontier` takes `forms`, `define` takes `effective_from`, and `open` takes `as_of` and
  `unapproved` (#7758).

### Packaging

- **Added: a standalone `kkernel` archive on each stable release.** Publishing a release now
  attaches `kkernel-aarch64-apple-darwin.tar.gz` and `kkernel-x86_64-unknown-linux-gnu.tar.gz`,
  each with a `.sha256` file, so installing without Python or a Rust toolchain is a download.
  Each binary is built from the tagged commit with the same features as the binary in the Python
  wheels, and checked to report that commit in `kkernel --version`. The Linux binary needs glibc
  2.31 or newer (#6653).

### Comm, schedule and tasks

- **Changed: `gtd.transition` to the status a task is already in records a note.** Called with a
  nonblank `note`, it now stores the note as the task's transition note, raises the task's
  version and appends one audit row, and answers `transitioned: false` with `note_recorded: true`.
  The task's status is not moved and no transition is counted. It used to refuse the call so the
  note would not be lost. Without a note it is still a read assertion that writes nothing. Inside
  an atomic batch a same-status note is still refused, since that step cannot write (#7558).
- **Added: `gtd.assign` takes `to` as an alias for `assignee`.** A request that supplies both
  spellings is refused, even when they agree or one is null (#7558).

### Email

- Tokens of an `Authentication-Results` header are separated by space, tab, CR and LF alone
  (RFC 5322 section 3.2.2). Another Unicode space is now part of the value that holds it
  (RFC 6532 section 3.2).

### Tool registry

- **Registry rows can store and return a body.** `tool.register` accepts text or an existing blob reference as a body rendition. `tool.read` returns its text under the registry decision, optionally restricted to a line range. `tool.ingest` can read skill files under the configured import root and store their bodies. `tool.describe` and `tool.suggest` report body presence and size. Body text is not indexed for suggestion (#7606).

### Upgrade notes

- **Daemon protocol version 9 requires matching bridge and daemon versions.**
  Upgrade and restart both sides when deploying this change. Version mismatch
  follows the existing refusal and recovery rules. Rust crates: `DaemonRequestFrame`
  gains `save_response`; full struct literals must supply it. The
  `DaemonDispatch::dispatch_with_error_detail` method gains a `save_response`
  parameter, so callers and overrides must supply it. Its default implementation
  refuses requests for complete saved replies (#7606).
- **The first open of a store from before migration 065 builds a graph index.** Migration 065
  adds `idx_graph_edges_target_relation` on `graph_edges(target_id, relation)` inside that open,
  so the open takes longer as the edge count grows, about 1.3 s per million edges as measured.
  For 5,000,000 edges the 065 step took 6.5 s of a 6.9 s open, and for 100,000 edges 0.19 s of
  0.22 s; an open with nothing left to migrate took under 2 ms. Measured with a release build on a
  16-core Linux x86_64 machine, SQLite 3.54.1 in WAL mode, without controlling the operating
  system's file cache. The pause happens once per store, and a store already past 065 does not
  see it (#6459).
- **`kkernel mcp` lists packs, not verbs, unless told otherwise.** A client that reads verb names
  from the `request` tool description now finds one row per pack; it calls `verbs(pack=...)` for
  the names. To keep the full catalog, add `--catalog-verbosity full` to the client's `kkernel mcp`
  arguments.
- **`kkernel exec --namespace <ns>` writes to `<ns>`.** A script that passes a namespace other
  than `local` and relies on its operations writing to `local` now writes to `<ns>`, including
  each line of an `--ops-file`. To keep writing to `local`, leave the flag out or name
  `namespace="local"` on the operation. Configuration still never chooses where an operation
  writes: an `[actor]` in a config file leaves writes in `local` when the flag is absent.
- **Upgrade every server that reads a store before loading a yes/no premise into it.** A stored
  premise leaf rejects members it does not know, so a build from before this release fails to read
  a rule that compares a true or false answer, and a `khive.forms/7` export does not replay there.
- **Pack schema plans have a `postgres` migration list.** `SchemaPlan` in khive-runtime and
  `PackSchemaPlan` in khive-db gained a `postgres` field. A pack that writes either one field by
  field adds `postgres: &[]`, or ends the literal with `..Default::default()` (#7750).
- **A `kind = "postgres"` backend needs a `postgres` build.** A `kkernel` built without the
  `postgres` feature refuses such a backend by name at startup, and `full` does not include it.
  Build with `cargo install --path crates/kkernel --locked --features full,postgres` to serve one.
- **Form documents with an unknown top-level member no longer load.** Remove or rename the member
  `forms.load` names in its refusal; nothing already stored changes.
- **Answers to a `date` field are written `YYYY-MM-DD`.** A caller that answered a date field in
  another form (`12/11/2026`, `2026-12-11T10:00:00Z`) rewrites the answer; until then the line
  reads as missing and the answer is listed under `unresolved_answers`.
- **A form's `source.sha256` is 64 hex digits.** A form document whose source digest carries an
  algorithm prefix, or is not a whole SHA-256 digest, is refused by `forms.load` until the value is
  written as the bare digest; forms already loaded keep theirs.
- **A document record's digest names its algorithm.** A caller of `operation.record` that gave a
  document's digest as bare hex writes `sha256:<hex>` (or the algorithm it used). Records written
  before this release keep their value: they read, export and import as they are, and
  `operation.export_records` lists them, each `document` record's `payload.digest` as it was
  written.
- **`operation.open` with no `version` no longer takes the latest published version on a type
  whose versions name approvers.** It takes the greatest version in force, so a version published
  by `operation.define` and not yet approved is not opened by default, and a type with no version
  approved in the namespace the call writes is refused `no_version_in_force`. Approve the version,
  or name it with `unapproved: true`. A type none of whose versions names approvers opens as
  before. Types moved into a store by bundle arrive without their approvals (#7779).
- **An approval no longer carries to bytes a later version changed.** A part of a version counts
  an approval held for an earlier version only when the version it follows, or the newest approved
  version below it, read that approval for a part with the same digest. A version that brings back an older version's bytes after a later
  version changed them is not approved until those parts are approved again, and `open` with no
  `version` keeps taking the later version until then. A version that differs from the one it
  follows in its version alone keeps every approval, as before, and a part a version keeps
  unchanged from the one it follows keeps the approvals that version read, approved or not
  (ADR-222 A44.6).
- **The first start adds three columns.** SQLite stores gain
  `operation_definitions.effective_from_us`, `operations.opened_unapproved` and
  `operations.opened_as_of_us` on start; Postgres stores run operation migration 6. Existing rows
  read as effective from their publication time and as opened with `opened_unapproved` and `as_of`
  null. A records document that carries `opened_unapproved` or `opened_as_of_us` does not import
  into an earlier build.
- **Operation refusals are `invalid_input` with a `code`.** A caller that recognised an
  operation refusal by kind `runtime_error`, or by kind `storage` with code
  `writer_task_request_failed`, reads kind `invalid_input` and `code` instead.
- **A binding of another kind than its slot is refused.** An operation that already holds such a
  binding keeps it, and the binding exports and imports as written; `operation.export_records`
  lists every binding with its identity's kind, so a caller can find them by reading the slot's
  kind in the type. Opening, binding or recording one anew is refused `slot_kind_mismatch`. The
  kinds are compared as terms, with no kind under another: an identity of kind `person` bound to a
  slot of kind `party` is refused unless a term list names `person` as an alias of `party`. Bind
  the kind the slot declares, declare the slot with the kind the identities carry, or add the
  alias.
- **A records document that says an unapproved version was approved does not import.** A document
  exported from a store where the version was approved imports into one where it is not only after
  the version is approved there, or with that operation's `opened_unapproved` set to `true`.
  Operations already in a store are not read again.
- **Publishing a held version again with another `effective_from` is refused.** A caller that
  republished a version to move the time it takes effect from publishes a new version with that
  time; the held version keeps its own.

### Documentation

- The multi-backend guide says which `link` calls cross backends: a single link sent through the
  multi-backend MCP server with full UUIDs for both endpoints. A bulk `links` array, a name or a
  short ID, and a direct registry call resolve both endpoints on the local backend.

### Security

- `lettre` 0.11.26 (RUSTSEC-2026-0665 to RUSTSEC-2026-0669). A long outbound email body could take
  quadratic time to prepare for SMTP.
- `exec.run` on macOS refuses System V shared memory, semaphores and message queues. Such an object
  outlived the run that made it and counted against a limit the whole host shares. The profile
  template digests in `exec.identity` change.

## [0.28.0] - 2026-12-09

### Packaging

- **Python wheels include `kkernel` on Linux and macOS.** The `khive` distribution
  provides x86-64 and ARM64 platform wheels with the knowledge graph, forms and operation
  packs. Linux wheels target glibc 2.31. Windows and other platforms use the pure wheel
  with remote HTTP transport. PyPI publication uses the repository's PyPI token and requires the
  `PYPI_PUBLISH` repository variable to be true for a published release.
- **Local daemon startup reports failures promptly.** An early exit reports its status and
  the daemon's stderr; a timeout includes the stderr tail.

### Upgrade notes

- **An untyped operation frontier returns a dependency graph.** `operation.frontier` now reads
  an operation opened without a type, using its document records and any forms named in the call.
  It follows missing document requirements through their types' current form revisions; at every
  depth, named document forms are selected and an unnamed document or no document selects all
  current forms of the type. The reply includes a top-level `graph` of at most 10,000 edges and
  each item has an `id`, `depth` and `paths` containing its incoming edge IDs. Edge IDs are stable
  only within one reply. One-of document members are grouped by Forms' normalized group name.
  The read refuses `untyped_frontier_too_large` when a work limit is exceeded and
  `untyped_frontier_field_unresolved` when it cannot safely resolve a field. `operation.check` on
  an untyped operation reports `field_not_loaded` findings for field reads that find no node and
  returns `type_checks: "not_assessed"` (#7236). On an untyped operation, a fact field given as an
  id that no forms node has now reads as a field the forms pack does not hold, as an absent name
  already did: the check reports it as `field_not_loaded` where it returned an error before. Trace
  and the typed reads still refuse such an id.
- **Namespace moves refuse pinned pack data.** A move now refuses before writing when the
  source namespace holds operation or charter rows, naming the pack, table and row count.
  Earlier builds could leave those rows behind. Move a namespace only after resolving its
  operation and charter data; namespaces without such rows continue to move.

- **Pack selection follows the build.** The default build links kg; the `operations` feature
  adds forms and operation, and `full` links every production pack. The opt-in agent,
  telemetry, web, formal and moodboard packs are not in `full`; each keeps its own feature.
  Without an explicit pack selection, all linked packs except telemetry load, so a `full`
  build now also loads charter, forms, operation and projects, and a build that links an
  opt-in pack loads it. Name the set with `--pack`, `KHIVE_PACKS` or `[runtime].packs` to
  keep an earlier selection. Telemetry loads when named by `--pack` or `KHIVE_PACKS`, and
  requires its carrier configuration. Operator builds use `full` plus the opt-in packs.
  Reindex and `sync --embed` inspect the store before writing; if an unlinked pack's
  data is present, they refuse with `reindex found {pack} data; rebuild kkernel with
  the pack-{pack} or full feature`. Stop every process that writes the store before
  running a scoped reindex.

- **`[gate]` namespace bindings can enforce.** With `namespace_binding_mode = "enforce"` a
  read of a bound namespace by an actor outside its `read` list, or a write by an actor outside
  its `write` list, is refused as `namespace_not_bound: <actor> may not read "N"`. Configuration
  load refuses an enforced table that the configured `[actor] id` and `visible_namespaces` reach
  outside its `read` list. `memory.recall` with `include_source_id` and `knowledge.lint` are
  checked against the caller's whole default read set. Reads and writes by id are not covered.
  A row whose `write` lists an actor its `read` leaves out fails configuration load, naming the
  namespace and the actor, since a write of a namespace reads it.
  Rust crates: `NamespaceBindingMode` gains `Enforce`, so an exhaustive `match` needs the arm;
  `NamespaceBindingError` gains `WriteOutsideRead`; `NamespaceBinding` is re-exported from
  `khive_runtime`; `PackRuntime` gains `reads_default_read_set`, which defaults to `false`.
- **An embedding host can dispatch a call with a read set it names.**
  `VerbRegistry::dispatch_as_with_scope(verb, params, verified_actor, scope)` dispatches as
  `dispatch_as` does and reads exactly the namespaces of a `RequestScope`, with no `local` and no
  actor namespace added. A call that names no namespace writes the scope's write namespace. A
  call that names one outside the set is refused before the gate, and a change set with an
  operation naming one is refused whole. Nested dispatch from a handler's token keeps the
  scope. Reach by id is unchanged.
- **A visible namespace that does not parse refuses the call.** An entry of
  `RequestIdentity.visible_namespaces` that is not a valid namespace was dropped with a warning,
  so the call read a smaller set. It now refuses the call as invalid input naming the entry, on
  ordinary dispatch, intercepted reads and registry search, and a daemon frame carrying one is
  refused for that call. Rust crates: `RequestIdentity` gains `scope: Option<CallScope>`, so a
  struct literal that names every field must set it (`scope: None`).
- **An identity kind may not contain a colon.** `operation.define` refuses a slot whose
  identity kind holds one, and a write that names an identity refuses it before writing. A
  kind and a key are joined with a colon when they are compared, so a colon inside the kind
  could read as another identity. Stored records are unchanged (#7619).

### Storage

- **`blob.get` can return UTF-8 text.** Set `as="text"` to return `text`, optionally
  selecting lines and Unicode scalar values with `line_range` and `char_range`. Invalid
  UTF-8 is refused; default base64 reads and byte ranges remain available (#7606).

### Git

- **`git.check_runs` reads the check runs at a commit.** It takes a full commit id, or a branch
  whose head it reads once by exact name, and returns the runs in the checks shape `git.pr_state`
  returns, with the same conclusion filter, counts and 500-run cap. A run of a job that runs only
  on a push carries the id `git.check_log` takes. It is a repository read and writes no receipt.

### Server, configuration and CLI

- **Help and configuration guidance describe operation definitions, backend links and memory recall freshness.**
  `operation.define` documents outcome steps, status words, checks and variants. The configuration
  guide explains routing for communication, forms and operations, including cross-backend link
  limits. `memory.remember` help and reindex guidance describe when vector changes reach recall
  (#7606).
- **The MCP client no longer waits without a bound for a daemon that is booting.** After its
  five-second readiness window, a client that finds a boot in progress waits for the daemon's
  boot lock until the request's deadline, and never longer than 30 seconds. A lock still held
  then returns `daemon_slow` with `phase: "before_dispatch"` and `domain_disposition:
  "not_committed"`, so the request can be retried. The client still never falls back to local
  dispatch while a boot may be in progress (#7546).
- **A read refused because the request's read deadline passed now says so.** Its message ends
  with the deadline's seconds, that it passed while this read was running, and that
  `KHIVE_REQUEST_READ_TIMEOUT_SECS` sets it, from 1 to 86400 seconds, and the failed entry
  carries `read_deadline_secs`. Its kind, code and disposition are unchanged, and a read stopped
  by a cancellation or by a shorter budget inside the request reads as before. `kkernel exec`
  help now says that each `--ops-file` chunk of up to 100 ops, `--serial` or not, runs under one
  such deadline from the chunk's start, and an `--ops-file` run in which any op failed or aborted
  ends by printing those counts on stderr, with or without `--strict` (#7563).
- **Under `kkernel exec --ops-file --serial`, each op gets a read deadline of its own.** It is
  `KHIVE_REQUEST_READ_TIMEOUT_SECS` seconds, widened only for that op's own `comm.inbox` wait, and
  starts when the op starts, so a chunk's later ops no longer lose the time its earlier ones used.
  An op refused at its deadline fails alone, and the next op starts with a full deadline
  (ADR-099 Amendment 8). Without `--serial` a chunk keeps one deadline shared by its ops, and
  inline `exec`, the MCP `request` tool and the daemon keep one per request. The refusal now
  reads "the read deadline", and where a `comm.inbox` wait widened the deadline past the setting
  it names the setting's seconds and the wait. `khive_storage::scope_request_read_ceiling` takes
  the setting the deadline came from, and `request_read_ceiling_passed` returns a
  `PassedReadCeiling` with both (#7564).

### Python client

- **The Python client's socket timeout now bounds the whole request.** `SocketTransport` gave
  each connect, send and read the full timeout, so a daemon that sent part of a reply inside
  every window could hold a request open without limit. The timeout is now one deadline for
  the round trip, and a request that passes it raises `TransportError` naming the timeout
  (#7547).

### Comm, schedule and tasks

- **Due acknowledgements can be read per recipient.**
  `RecipientTransportStore::list_due_acknowledgements_for_recipient` and
  `KhiveRuntime::due_acknowledgements_for_recipient` return only the due entries whose binding
  names the given `recipient_agent_id`, oldest first, with the same 1,000-entry page bound. A
  store-wide read could fill every page with other recipients' older pending entries, so a
  recipient's own acknowledgements were never reached. Migration V73 adds the index the new read
  uses (#7543).

### Forms and operations

- **`operation.conform` preserves pinned placements, validates conflicting arguments, and reads bindings by role, qualifier and identity kind as `operation.propose` does.**
- **Trace ordering is bounded and uses bit rows.** A trace over 1024 elements is refused as `trace_too_many_elements` (#7590).
- **Forms writes cannot commit while a replay marker is present.** `forms.load`, `forms.add_item`,
  `forms.same` and `forms.split` check for the namespace's replay marker in their write transaction,
  including when the replay began after the call's initial check. A refused write leaves no changes
  (#7583).
- **Abandoning a replay reads only the keys held by each unit's nodes.** Key reads for a unit no
  longer grow with the other keys held in the namespace; keys changed after the replay wrote a
  node are still included in its deletion. `KhiveRuntime::held_entity_keys_for_ids` returns the
  held keys for a list of entity ids in the token's namespace (#7585).
- **`forms.add_item` can bind an option to a choice value.** Pass `value: {field, value}`
  naming a field on the form and one of its values. Unknown fields or values, and values of
  another field, are refused without writing. The item view and export retain the binding;
  omitting `value` keeps the existing behavior (#7586).
- **Form revisions can record their printed number and edition.** `forms.load` accepts optional
  text members `printed_number` and `printed_edition` on the document. Form views show the
  supplied values, and export and replay preserve them. Replay refuses non-null, non-text values
  for these members; `form_id` and `revision` continue to identify the loaded revision (#7587).
- **A printed rule can give an enabled line its necessity.** When the rule holds, its
  `necessity` applies to each item it directly enables. If several holding rules give one,
  the strongest applies; otherwise the line keeps its own necessity. The order is
  `required`, `at_least_one_row`, `one_of`, `not_stated`, then `optional`. Export and replay
  preserve the property, using `khive.forms/2` when it is present (#7588).
- **Form items can retain the words printed at them.** `forms.load` and `forms.add_item` accept
  an optional item `description` as exact text; item views, export and replay preserve it. The
  forms documentation explains grouping, issuer edges and the line/item terminology (#7606).
- **Form fields can hold booleans and lists.** `forms.load` accepts `boolean` and `list`
  fields, and `forms.check` accepts their JSON values. An operation step can require those
  same types, and declared facts can use `boolean` and `array` respectively. List comparisons
  preserve element types and distinguish an empty list from a list containing `[]` as text.
  Exports containing either field type or a proposal of one use `khive.forms/3`; replay refuses
  those fields and proposals under earlier markers (#7606).
- **Operation help explains requirements, holds and recorded acts.** `operation.define` shows
  conditional requirements and hold rules, and explains how steps name fields and documents.
  `operation.frontier` explains how requirements hold steps back and how recorded acts count;
  `operation.record` clarifies which acts can share a call with facts (#7606).
- **Observation terms can restrict their producer identity.** An observation item may name its
  producer with `by: {kind, key}`. A rule's `by` slot matches that identity against the current
  binding. Existing terms without `by` keep their behavior and type digests (#7606).

- **`operation.propose` proposes version 1 of an operation type from one trace group.** It reads
  the operations of a goal whose trace has the key `operation.traces` gave, and builds one slot per
  role and qualifier, one step per element named by its act type, and the order the trace shows.
  A fact in an act's own change is a requirement where the step's form asks it and a product
  otherwise (`read` where a document of that change states it). Lines only part of the group
  gives, facts about an identity no slot binds, and products whose order the group did not show
  are listed beside the candidate rather than put in it. Each line carries the traces read that
  counted it and, where a form states it, that form's page, label and source digest. The
  candidate is measured against all N operations of the goal and submitted as a kg proposal of
  one note; the same proposal made again is refused while the first is open, or after it was
  rejected over the same operations. Called with a namespace named, it writes the proposal there
  and reads the operations in the caller's default read set (#7237).
- **`operation.contract` and `operation.approve` approve operation types part by part.**
  `operation.contract` gives each part of a published version, or of a version 1 proposal's
  candidate, with its digest, the roles that may approve it, the approvals that count and those
  that do not with the reason. `operation.approve` writes one approval of one part in a role; a
  row keeps counting for every later version whose part keeps its digest. The roles each actor
  holds come from a new per-namespace approver list that `operation.define` loads
  (`approver_list`), and an actor never approves a version it published or proposed. The approval
  that completes a version 1 proposal publishes the candidate in the same unit, records who
  proposed it and from which proposal, and then approves the kg proposal; a proposal withdrawn or
  rejected first publishes nothing, and a second proposal for a type already published is refused.
  Called with a namespace named, both read the caller's default read set beside it: `approve`
  writes its row in the namespace named, and `contract` lists that namespace's approvals (#7237).
- **`operation.conform` reads how an operation's history departs from a type.** Given an operation
  alone it reads the version the operation pins; given a type and version, or a version 1
  proposal, it reads the operation against that published version or that candidate. It lists
  acts that fit no step, steps done before their preconditions held, steps done while a hold rule
  held them, steps done while a requirement was unmet, and asked steps never done, with a count of
  each kind. Against a version other than its own, an operation's acts are placed by act type and
  by the role and qualifier of the slot that did them, the bound identity's kind choosing where two
  slots of the version carry the same role and qualifier. `operation.propose`'s measure places
  acts the same way, so an act that gave its role alone now fits only a slot with no qualifier,
  and an act by a slot the version does not carry fits no step. Called with a namespace named, it
  reads the caller's default read set beside it, as `contract` does. It writes nothing; the gate
  classifies it as a read (#7237).
- **`operation.list` and `operation.get` find operations.** `operation.get` returns one
  operation's header: its namespace, its type and version or null, its parent, the time it was
  opened, its goals, and its latest observation's word with what the namespace's newest word list
  says the word means. `operation.list` returns those headers a page at a time in order of opened
  time, filtered by goal, an opened range, typed, an identity a binding names, and a trace key from
  `operation.traces`. Both write nothing; the gate classifies them as reads (#7235).
- **`operation.trace` and `operation.traces` read the order an operation's records took.**
  `operation.trace` gives an operation's elements, each an act type, document type and role
  (any of them null), the order between them that the forms graph allows, and a trace key; beside
  each element, the elements directly before it (`directly_before`), the names (never the values)
  of the fields that had a value before and after it, and the graph keys of its act type and
  document type. An element comes before another only when it was observed earlier and the later
  element's document type needs the earlier one's: a requiring line names it, or an asking line
  asks a field it states. `operation.traces` groups the operations a call reads by trace key,
  filtered by goal, document type, act type and typed (goal and typed narrow the read before its
  cap of 10000 operations), and lists the operations it cannot trace with the refusal code
  (`trace_step_unknown`, `trace_act_type_ambiguous`, `trace_document_type_ambiguous`,
  `trace_role_ambiguous`). `voided=drop` leaves out the records an observation sent back. Both
  write nothing; the gate classifies them as reads (#7235).
- **`forms.neighbourhood` answers a list of names against one read of the forms graph.** The new
  `nodes` parameter takes 1 to 1,000 node names in place of `node` and returns
  `{depth, replies}`, one entry per name in the order given: `{node, reply}` with the reply
  `node` would give, or `{node, refused}` with the refusal it would give. A call naming both
  `node` and `nodes`, an empty or longer list, or a bad depth is refused whole (#7561).
- **`operation.define` no longer reads the forms graph once per name it checks.** The fields
  its steps produce, the places it names and the document types it names are each checked with
  one list read, and the graph write reads one target's field links with one list read. With 60
  produced fields beside 100 loaded forms of 74 lines, a define loads the forms graph 3 times.
  Refusals keep their codes and messages. `operation.frontier` and `operation.resolve` still
  read one name per call (#7561).
- **A field `operation.define` cannot find is refused with the two ways to declare it.** The
  `unknown_field` refusal of a name no loaded form holds now says that a field is declared by
  `forms.load` of a document that lists it and has an item stating it (a `system: true` document
  type for a record a system keeps) or asking for it (a document type with an origin for a line a
  person fills in), or by `forms.add_item` on a loaded form and then `forms.same` with
  `new_field` when the reply is `no_match`. The `operation.define` help says the same and gives a
  worked example: load a one-line system register, then define a type whose step produces its
  field. The refusal's code is unchanged (#7566).
- **`operation.define` names the member of a document that does not fit.** A malformed document
  was refused as `invalid_document` with serde's message alone, such as `invalid type: map,
  expected a sequence`, and no place in the document. The refusal now leads with the member's
  path, such as `operation_types[0].steps: invalid type: map, expected a sequence` or
  `word_list.words[0].means: unknown variant`, and a term that does not parse names its path
  inside the term. The `document` help ends with one small complete example document (#7568).
- **The unknown-choice refusal says how to repair it:** name one of the field's values, or
  list the field under `document.fields` with the value among its values (#7621).
- **`operation.trace` reads an operation's records in batches** (#7599).

### Fixed

- `operation.approve` checks the proposer, the newest approver list and the allowed role before
  recovering a published proposal. A refused call leaves the working graph and proposal unchanged.

## [0.27.0] - 2026-12-07

### Upgrade notes

- **`operation.frontier` can report a step done that it did not report before.** An asked unit
  with no act of its own counts as done when a later live act of the selected variant follows
  it, and `steps[].units` gives it `basis: "inferred"` with `inferred_from: {step, identity?,
  sequence}`. The same records can therefore read as further along after the upgrade. No act is
  written for an inferred unit, and `operation.check` compares a fact against the source record
  (#7351).
- **`operation.frontier` replies carry new members.** Each step gives `units`, the reply gives
  `acts: {recorded, inferred}`, and each item of a step that names a carrier gives
  `via: {slot, identity?}`. `group_by="via"` groups items under their carrier (#7351).
- **`operation.define` takes `via` and `approvers`.** A step type or an inline step may name
  `via`, a non-repeating slot; an undeclared carrier is refused as `unknown_slot` and a repeating
  one as `via_repeats`. An operation type may declare `approvers`, which must give at least one
  role for every requirement, every performing slot and the outcome (`approver_part_unknown`,
  `approver_part_missing`). A definition that names neither keeps its stored digest (#7351).
- **`[gate]` accepts namespace bindings in observe mode.** `[[gate.namespace_bindings]]` rows
  with `namespace_binding_mode = "observe"` record on an allowed request's audit row the reads
  and writes a binding would refuse (`would_refuse`, `would_refuse_by_id`); nothing is refused.
  A configuration without the keys keeps its behavior and fingerprint. Direct struct literals
  of `khive_runtime::GateSectionConfig` must set the new fields (#7537).
- **Gate requests name what a call writes and what it reads.** Each request a gate checks carries
  `write_namespace` and `read_set`, filled from the namespace the call writes and the namespaces it
  reads. Both are omitted when unset, so an older request parses and serializes as before, and no
  gate decision or configuration fingerprint changes (#7532).
- **Upgrade every binary that serves a store before loading the new Forms rule features.** Lines
  with `necessity:"not_stated"`, subject-scoped or grouped premises and learned rules are exported
  as `khive.forms/2`, and replay refuses a version-1 document that carries them. An older reader
  evaluates a grouped rule as one conjunction (#7302).
- **The first start after the upgrade runs migrations 071 and 072.** Migration 071 adds an
  ordering index for pending entity index work (#7477). Migration 072 installs the three partial
  indexes the memory supersede census reads through; on a large store that first start takes
  longer while it builds them (#7481).
- **Graph reads follow the caller's read scope.** `neighbors` and `traverse` omit records outside
  it, and `get` on an edge lists only the annotating notes the caller can read. A caller that saw
  such records before now gets shorter results (#7301).
- **Some writes that succeeded before are now refused:**
  - `operation.open` and `operation.import_records`, with or without a type, in a namespace that
    publishes any operation definition, with `instance_in_type_namespace` (#7301, #7322);
  - `operation.define` with a goal or word list over 1,024 entries or 262,144 bytes of compact JSON
    (#7334);
  - a task write whose `context_entity_id` names nothing or an entity outside the caller's readable
    namespaces, both with `context_entity_id <id> is not a readable entity` (#7425, #7427, #7429);
  - creating or merging a memory whose `properties.supersedes` names a missing or unreadable memory
    (#7501);
  - `text_export` with a `repo:` path that is absolute or climbs out of the repository (#7301).
- **A strict daemon refuses to start beside a running daemon with different packs.** Strict Unix
  stdio startup stops when a bounded probe confirms another pack fingerprint, and names the
  mismatch with the restart remedy (#7393).
- **`[embed].auto_embed` is honoured at MCP host startup and by `kkernel`.** Check the setting if a
  host relies on embedding at create (#7384, #7386).
- **Rust crates:** `khive-runtime` no longer exports the partially screened neighbour window or its
  raw-window method; the `Vec`-returning neighbour reads are unchanged (#7359). The storage trait
  gains a deadline-bounded database copy method whose default reports it unsupported, so existing
  implementations still compile (#7421). `RuntimeError` gains
  `StaleRecipientIngress(StaleIngressHandle)`, so an exhaustive `match` needs the arm:
  `ingest_verified_recipient` returns it, where it returned `InvalidInput`, for a handle minted by
  another runtime instance or one whose channel was registered again or unregistered since. The
  text and the wire projection are unchanged, and a ticket naming another recipient still refuses
  as `InvalidInput` (#7533). `PackRuntime` gains `write_namespace`, for a pack whose write lands
  outside the namespace of the token it was given (#7532).

### Git

- **`git.log` returns parents and bodies, and `git.is_ancestor` compares two commits.** Parent ids
  come in order and complete commit bodies are optional, preserving Unicode, newlines and NUL
  characters; a reply with bodies is marked untrusted. `git.is_ancestor` runs under the repository
  read allowlist and its own policy, with explicit refusals for missing objects and process
  failures (#7324).
- **`git.diff(inline=true)` adds a cleaned preview** of at most 16 KiB, with complete byte counts
  and alteration and truncation flags, beside the unchanged full diff blob (#7319).
- **`git.issue_open` opens an issue** with verified identity, an exact response check and a durable
  receipt, and never retries an uncertain result (#7323).
- **Checkout and commit replies name the root tree.** `git.checkout` and `git.commit` return the
  root Git tree id of the commit they name, reused receipts included. A failed `git.fetch` names its
  transport class and, when one was observed, the HTTP status, without native error text (#7339).
- **A successful commit keeps its result when the read after it fails.** A paths-form `git.commit`
  whose metadata read fails names the branch when the commit id is unavailable, keeps a verified
  sha when the tree read fails, and gives a reason for each missing field (#7405).
- **Platform refusals keep their status and message.** A refused platform API call carries its HTTP
  status and a cleaned platform message in the reply and the receipt. Pull request open, review
  and merge refusals also name the call that was refused, as `step=<name>` in the reply and
  `remote_refusal.step` in the receipt (#7440).
- **Public write screening rules can be configured.** The host-selected Git write configuration
  accepts `[git_write] public_write_rules`: bounded literal rules with an `id`, the `fields`
  screened (`title`, `body`), a `contains` literal and an optional `ascii_case_insensitive`. The
  Runtime validates them before opening storage, embedded callers included. A configuration found
  by discovery cannot supply them, diagnostics never print a rule value, and an absent or empty
  list keeps the existing Git policy identity. The rules are accepted and validated; no Git write
  is screened by them yet (#7495).
- **`git.pr_list` selects by head branch and `git.issue_list` by label.** `head` names one branch
  of the configured repository and `label` one literal label. The selector goes to the platform on
  every page, and a returned row that does not match it refuses `remote_response` (#7518).
- **`git.issue_comment` and `git.issue_close` write to issues.** A comment is verified byte for
  byte against the body sent. A close is allowed to the opener, known by the platform's author or
  by the caller's own `git.issue_open` receipt for that platform repository and issue, and to
  anyone else only under the `git.issue_close.others` policy. A pull request's number is refused
  with `target_is_pull_request` (#7520, #7528).
- **`git.pr_update_branch` brings an open pull request's branch up to date with its base,** bound
  to the head the caller read. The platform merges later, so the verb reads the pull request again
  and reports the update only when the head moved to a merge of the previous head and the current
  base; anything else is an unknown outcome that says what was read (#7524).

### Memory

- **`memory.supersede_census(cursor?)` reports supersedes that cross namespaces.** A read-only
  verb that pages through stored supersedes and reports those whose local memory target sits in a
  namespace other than the carrier's or the edge's own and other than `local`. Each page charges at
  most 1,000 rows or probes and returns `findings` (`property`, `edge`, `remote_target`,
  `local_dangling`), `examined`, `next_cursor` and `notice`; pass `next_cursor` back until it is
  null. A namespace the caller cannot read is reported as `unreadable`, and the cursor is bound to
  the issuing process, backend, caller and read scope. The verb writes nothing (#7492, #7481,
  #7484).
- **Supersede references are checked on create and merge.** Creating a memory with a non-null
  `properties.supersedes` checks the target as `update` does: a complete UUID naming a live memory
  in the carrier's namespace, shared `local`, or a namespace the caller owns, checked in the same
  transaction as the write; a refusal rolls back the whole unit. A memory merge applies the same
  check to a newly written reference against the state the merge leaves, refuses a newly copied
  self-reference, keeps a reference the survivor already held, and names the carrier and field on
  refusal before any write. The legacy `try_create_note` primitive is unchanged (#7501).
- **`memory.recall` takes `exclude_ids`** to fetch the next eligible memories. Exclusions are
  removed before ranking and the reply refills within the existing candidate and round limits; an
  invalid UUID is refused before retrieval (#7399).
- **`memory.remember` reports its annotation edge across namespaces.** When the source is held in
  another namespace the reply still lists the note's own `annotates` edge, and a replay reports the
  same edge (#7301).
- **Superseding a memory the caller cannot read** gets the same refusal as a missing target
  (#7342).
- **A memory batch screens its targets before reporting on them.** A target outside the caller's
  write, shared and owned scopes gets the same row refusal as an absent id, in preview and in
  execution, before its kind or namespace is reported; readable targets keep their diagnostics
  (#7403).
- **`khive-runtime` adds a bounded, resumable walk over stored memory supersede edges.** Its
  continuation is an authenticated, process-local cursor, now shared with the neighbour reader,
  whose behaviour is unchanged (#7484).
- **`memory.recall(include_source_id=true)` names a source in any namespace the caller reads.** A
  call with an explicit `namespace` no longer returns null for a source stored in another readable
  namespace; a source outside the caller's read set is still null (#7531).

### Search and graph reads

- **Neighbour reads are screened before they are returned.** Neighbours of an already resolved
  origin are screened without resolving it again, reads go through the screened registry window,
  a read that reaches a screened scan cap continues where it stopped, and the continuation is
  sealed by the runtime (#7348, #7353, #7369, #7373).
- **Entity search can rerank fused candidates by cosine.** Opt in with `rerank: true`; omission and
  `false` keep the existing ranking. It works in the pack and across coordinated backends that
  share one embedding space (#7395, #7397).
- **Knowledge search can run opt-in query expansion** through the Runtime's `query_expansion`
  policy and a registered generator, under fixed call, row, embedding and time limits. It needs the
  rerank option and an embedding model, and any refusal returns the saved original reply unchanged.
  The effective policy is part of the MCP configuration fingerprint (#7473, #7474, #7475).
- **Isolated backends and project installs share embedding models already loaded** with a matching
  configuration, while each backend keeps its own vector stores (#7378, #7380).

### Forms

- **`necessity:"not_stated"`** may be stated on asking and requiring lines; omission and null keep
  their defaults. Such a line creates no necessity-derived missing requirement, and the Operation
  frontier counts unmet requiring lines under `no_necessity` (#7302).
- **Rules accept subject-scoped premises and bounded alternatives** through
  `when: {any: [{all: [...]}]}`: 1 to 16 alternatives and at most 128 leaves. Scope stays inside
  the rule's own form revision, and an unresolved leaf keeps the whole rule unchecked. Existing
  unscoped conjunctions and answer placement keep their behaviour (#7302).
- **Learned rules** keep their provenance and 1 to 16 evidence references without gaining
  printed-rule authority: `forms.check` lists them in `learned_rules` with `checked:false`, and they
  gate no line and do not change consistency (#7302).
- **Rule conclusions can name an item by `{"label", "order"}`** when a label repeats on the form.
  The selector resolves only among the items of the rule's own form revision and refuses a
  fractional order; unambiguous string labels and export and replay identities are unchanged
  (#7301).
- **`forms.add_item` keeps the complete validated field proposal** as `proposed_field` evidence in
  its reply, item views and exports. Binding or splitting keeps the original proposal, and the
  Forms v1 export format is unchanged (#7301).
- **`forms.check` validates grouped rules only on the requested forms.** A malformed rule or a
  deleted premise target on another form no longer refuses an unrelated check; selecting that form
  still refuses (#7302).
- **Forms writes decide what is already there from the namespace they write.** `forms.load`,
  `forms.add_item`, `forms.same`, `forms.split` and `forms.replay` in a request that also reads
  another namespace holding the same form revision now load the form into their own namespace,
  where they failed in storage before (#7301).
- **`forms.same` with `new_field` logs its decision** on the new field, as binding to an existing
  field already did (#7301).
- **A printed rule stores no origin property** (#7318).
- **`forms.subjects` help and README** state the revision it reads by default (#7340).

### Operations

- **Frontier places use only each form's current revision,** selected by stored creation time
  with the revision string as tie-break. Removing a stating line can remove its place without
  falling back to older revisions; `form_revisions` still lists a current revision that dropped the
  line, and `as_of` and `basis` still select operation history (#7301).
- **Typed and untyped operations follow one namespace rule;** see the upgrade notes. The
  `operation.export_records` description states the rule (#7301, #7322).
- **Record exports are bounded and imports validated.** Export bounds its namespace and type
  selections; import checks conflicts before writing any row, refuses an existing operation outside
  the caller's read scope as export does, and checks the keys of each record payload (#7350).
- **Recording several acts in one call** builds one placement read instead of replaying history
  per act (#7341).
- **Operation help says how the current form revision is chosen.** `operation.frontier`,
  `operation.resolve` and `operation.decide` read the revision with the greatest stored creation
  time, with ties broken by the greater revision string in byte order (#7333).

### Projects

- **The projects pack.** A new `khive-pack-projects` crate with two read verbs, `projects.list` and
  `projects.describe`. The server records the projects it serves once at boot, and a project anchor
  that was deleted stays deleted (#7301).
- **A registered project is served even when its store cannot be given its own `project` entity**
  at boot; the failure is logged. Two live `project` entities whose names match the project's,
  ignoring case, are refused with both ids and names, where one was used silently before (#7317).

### Server, configuration and CLI

- **Workspace mirror.** A persistent daemon can mirror a project directory into Workspace
  documents. Set `KHIVE_MIRROR_WORKSPACE_ROOT` (an absolute directory) and
  `KHIVE_MIRROR_WORKSPACE_NAMESPACE` (a namespace the daemon's actor can write);
  `KHIVE_MIRROR_WORKSPACE_POLL_SECS` sets the scan interval, two seconds by default. The daemon
  starts the mirror after it binds and stops it on shutdown once admitted work settles. A file that
  cannot be read keeps its cursor and is retried on the next scan without holding back the others.
  An incomplete or invalid setting turns the mirror off with a log entry and the daemon keeps
  serving; read-only and demand daemons leave it off (#7469, #7471).
- **Configuration origin survives a launch.** `kkernel exec`, `kkernel kg apply` and a daemon
  launched on demand keep whether their configuration file was chosen by the host or found by
  discovery; a launched daemon receives `--config-discovered` for a discovered file, so it cannot
  supply public write screening rules across the launch. The startup disclosure and the refusal
  text report how many screening rules are in force, never a rule value (#7497, #7498).
- **Writer queue refusals report `not_committed` where nothing was written.** At boundaries where
  the refused write is the request's only domain write, the reply says `not_committed` instead of
  `unknown`: `comm.send` from an actor to a local actor with no attachments (#7451), and
  `stream.append` and atomic `stream.batch` of hook-free observations without embedding (#7450).
  The runtime carries the refusal's typed cause without allowing the whole operation to be replayed
  (#7449).
- **`kkernel db check` reports every selected backend,** including live WAL databases and backends
  that need recovery. A refused backend gets a row with its reason and does not hide a readable one
  (#7343, #7354).
- **`brain.event_counts` can group failed audits by verb and error class** with
  `group_by=["verb","error_class"]` (#7364, #7368).
- **Audit rows say more.** The row of a successful `update` carries `resource.record` with the kind
  of the record updated, the UTF-8 byte length of its name, content and description, and
  `properties_bytes`; it carries no id and no text, and a failed or refused update's row has none
  (#7301, #7491). Audits name typed handler policy refusals (#7388).
- **Writer attempt logs can time capacity waits.** With attempt logging on, writer attempt and queue
  saturation rows carry the wait for channel capacity, and saturation rows carry the caller's
  request id (#7426).
- **Storage failures stay out of replies.** Atomic storage details stay in kernel diagnostics while
  fixed GTD cycle refusals stay available to core-only atomic callers (#7377, #7417); a direct
  atomic rollback logs its storage cause with the reply still redacted (#7382); entity restore logs
  a storage failure once, as a rolled-back unit (#7482).
- **Agent replies keep declared structural root arrays,** including declared empty ones (#7360,
  #7362, #7363).
- **The read-only `kkernel exec` path boxes its continuation,** so it runs on a smaller thread
  stack (#7509).
- **An embedding binary can hand registrations to `kkernel mcp`.**
  `kkernel::cli::cli_main_with_registrations` is `cli_main` with the given `ServeRegistrations`
  passed to `run_with_registrations`; `cli_main` is that call with none. A configuration that
  declares more than one `[[backends]]` entry carries channels and plain residents, and refuses
  configuration validators, send routes, the node send route and residents with recipient
  ingress before it opens a store. `ServeRegistrations::require_prebuilt_compatible` is public
  for hosts that build their server before serving it (#7533).
- **Requests need less stack in debug builds.** The kg pack's handlers, the runtime dispatch entry
  points and the MCP request handler box their futures, so the deepest measured request needs about
  half the thread stack it needed before (#7539).

### Storage and durability

- **SQLite gains a deadline-bounded database copy** that returns the completed destination and its
  byte size (#7421, #7422).
- **Note-store initialization is asynchronous and bounded.** Concurrent callers share it and a
  bounded retry, and retryable failures do not use up its attempts (#7344, #7355).
- **Pending entity index work is recovered through bounded, guarded reads** (#7477, #7478).
- **Vector provenance is read in batches** on one SQLite reader, and reindex uses the batch read
  when it skips current vectors (#7418, #7419, #7420).
- **An interrupted SQLite read can stay joined** until its blocking worker has settled, as an
  opt-in scope (#7472).
- **A pack table rebuild verifies its rows** by a streamed count and digest (#7346).
- **Directory walks open ancestors as search-only handles,** so a store below a directory the
  process can traverse but not list opens and reloads (#7345, #7352).
- **The writer timeout sink warns with its drop counts** when it cannot append its final summary
  at close (#7335).
- **The dedicated checkpoint connection verifies its WAL settings** (#7461).
- **Cold note-store initialization no longer blocks the async worker.** Memory, Comm, GTD and KG
  handlers, kernel operations and code ingest await the note store, so a legacy sequence repair on
  first use runs off the worker (#7455, #7456, #7457, #7459, #7534, #7535).

### Comm, schedule and tasks

- **Held outbound email is reported.** Held rows keep their hold, `comm.health` shows both hold
  counts, and supervised scans carry them into the channel heartbeat (#7385, #7389, #7390).
- **A quarantined message reports accurately whether its original was retained** (#7376).
- **Concurrent first sends to one Telegram topic** share its creation instead of creating two
  topics (#7415).
- **`stream.append` and `stream.batch` appends run the note kind's preparation hook** before writer
  admission in both execution modes, so a batch append stores what a single append stores (#7510).
- **Scheduled-event claim, replay, recovery and finalization live in the Schedule pack.** An
  embedding host can drain its schedule store through the registry it already uses; the MCP server
  keeps its tick loop and replays through the same drain (#7401, #7402).

### Documentation

- **Design records:** ADR-222 `steps[].units`, Amendments 17, 18, 20 and 21, A21.2 on what a
  contract part covers, and acceptance fixtures that carry their own Forms documents (#7300, #7304,
  #7326, #7327, #7328, #7396, #7301); ADR-222 Amendment 15 accepted, with A15.11 reading places
  from the current form revision (#7295, #7297); ADR-223 Amendment 2, A2.1 to A2.7 accepted
  (#7293); ADR-182 Amendments 26, 30 and 31 accepted, Amendments 32 to 40 for the next Git verbs,
  and Amendment 41 on screening text before public Git writes (#7301, #7315, #7490); ADR-103
  Amendment 8 (#7489); ADR-021 Delta 4, memory reference validation during note merges and remote
  and dangling edge findings (#7499, #7506); ADR-133 Amendment 13 (#7451); ADR-019 Amendment 12
  accepted (#7479); ADR-014 Amendment 7 rule 8 clarified, so index recovery checks one
  host-installed maintenance authority with no default allow (#7470); ADR-007, namespace bindings
  at the enrollment gate and the default namespace as gate context (#7301).
- **Proposed design records:** ADR-008 Amendment 5, ordering variable-length GQL results by
  `_depth` and `_total_weight`; ADR-180 Amendments 4 and 15; and the retention class of tool
  registration correction events in ADR-168 (#7361, #7365, #7366, #7367).
- **Pack READMEs:** the Runtime README says the kg pack's `neighbors` now returns encrypted scan
  continuations (#7443), and the comm README says actor-addressed copies land in the request's
  write namespace, `local` unless `namespace=` is passed (#7444).
- **The documented SPARQL example runs** (#7338).

### Security

- **serde_json is updated to 1.0.157** for two advisories against 1.0.150 (#7541): RUSTSEC-2026-0649, where
  deserializing a `RawValue` from a map skips JSON validation, and RUSTSEC-2026-0650, where parsing a `Value`
  from untrusted input can overflow the stack.

## [0.26.0] - 2026-12-04

### Added

- A pack can declare a rebuild of its own tables for a changed `CHECK` constraint
  (`Pack::SCHEMA_TABLE_REPLACEMENTS`, ADR-028 Amendment A7). It runs once per store, inside the
  transaction that applies the pack's schema at boot, keeps every row, recreates the tables'
  triggers and indexes, and on any failure rolls back whole and refuses boot with a named error.
- The operation record kind check accepts `goal`. A store created before it is rebuilt once at
  boot to take the new kind.
- `operation.open` takes no `type` to open an operation with no type, `observed_at` for when it
  was opened, and `goals`, terms of the goal list of the namespace the operation is written in,
  each recorded as a `goal` record; a goal not in that list, or any goal where the namespace
  publishes none, is refused as `unknown_goal`; one open names at most 64 goals, and more are
  refused as `too_many_goals`. `operation.define` publishes a namespace's versioned `goal_list`
  and `word_list`. Frontier and check read past goal records. In a
  0.25.0 binary, frontier and check refuse an operation holding one, naming it (`record
  payload`), and read every other operation; its record and bind still append to it.
- `operation.record` takes bindings, facts, observations, documents and goals on an operation
  opened with no type. A binding names the `role` of its identity, with an optional
  `qualifier`, and its slot holds any number of identities; role and identity kind must be terms
  the forms pack has loaded (`unknown_role`, `unknown_kind`). An observation's word comes from
  the word list of the operation's namespace (`unknown_word`), and a word that means `sent_back`
  may name in `about` the act or document records it sends back (`unknown_record`), at most 64
  keys of at most 512 bytes each (`about_too_large`). A fact is
  taken on any field. A `goal` record is read against the goal list, on a typed operation too.
  Variants are refused there, and `operation.bind` refuses such an operation, pointing to
  `record`. A typed operation's binding takes no role or qualifier.
- A document record takes the `form` of its type it was made on and that form's `revision`, a
  revision only with its form; a form or revision the type does not hold is refused as
  `form_not_in_type`. Where every document record of a type names a form, frontier reads that
  type's requiring lines and its places through the named forms alone, so a line of another form
  of the type owes nothing there; one record of the type with no form reads every form again.
- An act on a typed operation may name its `act_type` and who did it, a slot (`by`) or a `role`,
  in place of `step`. It is placed on every step asked now (the type's and its chosen variant's,
  or those common to every variant while none is chosen) that has that act type and that party,
  leaving out steps an activate rule conditions; the reply names them in `steps`, and a retry of
  the item replays its first placement. An act that fits only conditioned steps is refused as
  `act_ambiguous`, one that fits none as `act_unplaced`. Placement reads the operation's records
  before the write; a call whose operation gained a record in between is refused as
  `act_placement_stale` and writes nothing. On a type that declares variants, such an act rides in
  a call with no other new record but goals, since a record of the same call could select the
  variant it is placed by (`act_placement_mixed`). In a 0.25.0 binary, frontier and check refuse an
  operation holding such an act, naming it (`` record payload: missing field `step` ``), and read
  every other operation; its record and bind still append to it.
- An act on an operation opened with no type names its `act_type` and `by` (a bound slot,
  `act_slot_unbound`, holding the identity it names, `act_identity_unbound`) or `role`, and may
  name the document record it was done on (`document`) or a document type (`document_type`); it
  names no step. Any item of `operation.record` may carry a `change` key, kept with the record,
  and every item of one call carries the same one. The key rides in the record's payload bytes,
  and a 0.25.0 binary reads past it.
- An operation keeps the time the store wrote it in a nullable `recorded_at_us` column of
  `operations`, added to an existing store at start, beside the `opened_at` a caller may state.
  `operation.open` and `operation.frontier` return it as `recorded_at`, null for an operation
  opened before the column existed.
- `operation.resolve` takes `operation` in place of `type` for an operation opened with no type.
  Its slots are the operation's bindings as held now, one per distinct slot name, identity kind,
  role and qualifier, and every one repeats; the relation rung places nothing there and no
  decision is read. An operation opened with a type is refused as `operation_typed`.
- `operation.export_records` returns the operations of the caller's namespace, or those named by
  `ids` or of one `type`, with every record, as one `khive.operation.records.v1` document, and
  `operation.import_records` writes such a document into the caller's namespace in one transaction.
  An import checks each record's digest against its payload and refuses, writing nothing, a
  changed payload, a sequence gap, a definition the store does not publish under the same digest,
  an operation already present, and a document over 10,000 records or 4 MiB of payload. Called
  with a namespace named, `operation.import_records` writes only there and reads the caller's
  default read set beside it, where it finds the types the document's operations pin.
- `git.pr_state` accepts a nonempty `conclusions` list to filter returned check runs. The reply names the
  filter while counts, total and truncation still describe the unfiltered read.
- `git.check_log` accepts `tail_lines` from 0 through 200, defaulting to 200. Zero omits the
  inline tail and keeps the log reference and metadata; stored-log and inline byte caps stay unchanged.
- Operation types accept variants selected from recorded facts and checks or pinned by a variant
  record. Frontiers report the choice and missing selectors, ask common and selected steps, and
  retain acts for later selections (#6894).
- Operation step inputs and requirements accept gap codes with a responsible party; frontiers attach
  matching codes and count uncoded gaps while preserving replies for types without codes (#6894).
- `operation.define` refuses a variant whose `when` reads, directly or through a named condition,
  whether a step that any variant names is done, with `selector_reads_variant_step` naming the
  variant, the term and the step. Such a selector can never read a counted act. A type published
  before keeps its stored bytes, and its variant is still selected by record alone.
- `KhiveRuntime::vector_model_metadata` resolves a registered engine's canonical storage
  identity and effective vector width without opening its index or loading model weights (#6680).
- `memory.recall` reports `limit_truncated` on successful object responses. Pass
  `include_result_status=true` to request that count-limit signal on any recall (#6701).
- `brain.event_counts(include_serve_ledger=true)` adds committed recall-target counts by UTC day,
  resolved actor, accounting profile and serve attribution (#6701).
- `brain.record_serve` accepts `ordered_targets=true` to record each target's position in the
  returned order, and `serve_attribution="configured_defaults"` for a serve that used the
  configured defaults with no profile (#6701).
- Waiting and someday tasks accept a revisit date. Use `gtd.revisit` to edit it in place,
  `gtd.tasks(revisit_due=true)` to find elapsed dates, and
  `gtd.counts(include_revisit=true)` to count dated and undated parked tasks (#6697).
- `gtd.tasks` and `gtd.next` accept `paged=true` for an explicit page envelope
  with a continuation offset. A separate `include_total=true` adds a count (#6695).
- Committed GTD writes record task, actor, and lifecycle facts in `payload.gtd_write`.
  Request audit rows carry `payload.gtd_write_diagnostic`, including links to committed
  events and evidence of unknown settlement or withheld events. In `brain.event_counts`,
  `group_by=["from_status","to_status","actor"]` returns `counts_by_transition_and_actor`,
  `missing_transition_evidence`, `settlement_unknown_count`, and
  `withheld_gtd_write_event_count`. The counts and event page report
  `scope.gtd_write_coverage` when GTD writes to a separate store (#6698).
- `khive-runtime` adds public `note_write::GtdAssignment` and
  `KhiveRuntime::create_gtd_assignment` for writing a task with its event. The doc-hidden public
  `KhiveRuntime::mark_gtd_event_coverage_gap` and `gtd_audit` module support pack
  and server integration (#6698).
- `fusion_strategy` in a new `[memory]` config section sets the strategy `memory.recall` uses when a
  request names none: `rrf`, `weighted`, `union`, `vector_only` or `keyword_only`. A request naming
  its own strategy, or passing a whole `config`, still decides its own recall, and brain tuning keeps
  the configured strategy. An unknown name fails startup naming the key, and a daemon started with a
  different default is not shared. Absent, recall keeps RRF with `k = 10`.
- `kkernel reindex --stale-only` re-embeds only the entities and notes whose vector for a model is
  missing, was written from different text, or carries no input fingerprint, and keeps the rest
  without an embedding call. The report's `stale_selection` counts current, missing, changed and
  unknown pairs. FTS documents are rebuilt as before; the knowledge pass fills missing vectors only.
- `kkernel sync` reports `entities_without_vectors` and names `kkernel reindex --stale-only` on
  stderr when any entity has no vector; `kkernel sync --embed` runs that reindex on the rebuilt
  database and prints its report as a second JSON line.
- `khive_vcs::sync` exposes `run_sync_with_engines` for an explicit model selection
  and `PreviousTarget` for the prior database's read status (#6702).
- A bulk `create(items=[...])` answers `vectors_pending` with the count of created rows the
  configured engines would embed and the command that embeds them; absent when there are none.
- `kkernel engine retire` removes what an embedding engine left in the store after it was dropped
  from `[[engines]]`: its vector table, its vector provenance rows, its ANN write-log and consumer
  rows, and it marks its registry rows `archived`. It reports only unless `--apply` is given, and
  the applied report gives the pages freed. With no names it reports every built-in engine the
  configuration no longer lists, and `--apply` without names is refused with that list, so an
  apply names what it removes; an engine still configured, under any spelling of its name, or a
  vector identity a pack registered, is refused. Rows under a model name an engine in service also uses are kept.
- Text search finds a query whose every term is shorter than three characters, such as a one- or
  two-character CJK word or `kv`, which the trigram index holds no term for. After MATCH, the store scans at most the
  newest 20,000 rows of the table (`DEFAULT_SHORT_TERM_SCAN_ROWS`, counted across namespaces) for
  rows whose title or body contains the terms, under the request's filter. Those hits come after
  every MATCH hit, newest first, scored below 0.05. `TextSearch::search_report` takes the bound
  per call (0 turns the scan off) and returns `TextSearchReport`, whose `short_term_scan` says
  how many rows were read and whether the scan stopped at the bound with older rows unread. A
  query with any term of three or more characters is answered by MATCH alone, and the scan runs
  only on tables under the trigram tokenizer.

- `memory.recall` answers a query whose every term is shorter than three characters through the
  text store's short-term scan on every text path. `fts_gather.short_term_scan_rows` sets its row
  bound (default 20,000, at most 100,000 with a larger value refused, 0 turns it off), whether
  or not `fts_gather.enabled` is set. When the
  scan stops at the bound with older rows unread, the recall is degraded: each hit carries
  `degraded: "short_term_scan_bound"` and a reason, an empty result is the `{results: [],
  degraded: true, degraded_reason}` envelope, and an ANN failure in the same recall keeps its
  `ann_unavailable` marker. `collect_text_hits_with_scan` returns the hits with the scan report.

- `KhiveRuntime::held_entity_keys` returns every key held in a namespace as `HeldEntityKey`
  (entity id, kind and key), ordered by kind then key, under the same namespace token as the other
  store reads. A key a soft delete released is filtered in the read itself, so its cost follows the
  held keys, and a key taken again is listed once under its current holder.
- `neighbors` takes an alias one entity holds as its anchor, matched case-sensitively as `resolve`
  matches it, and returns what the entity's id returns. An alias two or more entities hold is
  refused, naming each holder, and none is picked. A name still resolves first.
- `neighbors` with `projection: "full"` carries a note neighbor's `content` as `get` returns it,
  beside its `properties` (where its source is kept); an entity neighbor's `content` is null. The
  page stays bounded by `limit` and continues by `next_after`.
- `kkernel mcp --catalog-verbosity index` advertises one row per pack instead of one per verb:
  the pack, how many verbs it serves, and the `verbs(pack=...)` call that lists them. The text
  before the catalog is unchanged, `verb(help=true)` still returns full help, and the default stays
  `full`. With every linked pack loaded the catalog section is at most 1,536 bytes.
- `count` takes `kind="note"` with `group_by="note_kind"`: live notes in any status, counted per
  stored note kind over the caller's visible namespaces in one grouped query, without listing rows.
  `annotates` counts only notes with a live `annotates` edge to one record, each note once; an
  anchor that does not resolve to a record the caller can read is refused, never counted as empty.
  Message notes are never counted. A store without grouped note counts refuses by name.
- `KhiveRuntime::ingest_verified_recipient` is public and commits an inbound node delivery only
  under a `RecipientIngress` handle. A host claims the runtime's `IngressAuthority` once, before it
  loads packs (pack loading seals it), and `register_recipient_ingress` returns the handle for one
  channel's `(kind, slug)`, enrolled recipient, actor and write namespace. Unregistering, registering
  again, or another runtime instance ends a handle, and a stale handle commits nothing. A message
  the secret gate refuses is committed once as quarantined (`invalid_message`) with no plaintext.
- `ResidentComponentRegistration::with_recipient_ingress` starts a resident that commits inbound
  deliveries for one channel. A boot through `run_with_registrations` that registers such a resident
  claims the recipient-ingress authority, before it loads packs, on the runtime the comm pack is
  bound to; no other boot holds it, and `serve_server_with_registrations` refuses the resident.
  Before every start, the first and each restart, the host validates the component's configuration
  value, runs the resident's enrollment function on it, and registers the channel's `(kind, slug)`
  with the enrolled recipient, the host's actor and its default namespace. The start receives the
  new `RecipientIngress` handle and a handle from an earlier start commits nothing; the resident
  commits through `KhiveMcpServer::recipient_ingress_runtime`. The registration ends when the
  resident stops for good or the daemon shuts down. A start the host refuses leaves the resident
  permanently failed with a reason naming it and its channel. Two residents for one channel are
  refused at boot, and a host carrying such a resident must be the daemon or dispatch locally.
- `ServeRegistrations::install_node_send_route` installs the route that seals a `comm.send` to a
  `khive1:` address, once per boot; a second install is refused. The boot passes it to the runtime
  configuration before the runtime is built, so on a multi-backend boot it reaches the runtime the
  comm pack is bound to. The configuration's slot shows in `Debug` only as whether a route is
  installed and does not change `config_id`. A host carrying the route must be the daemon or
  dispatch locally, and `serve_server_with_registrations` refuses it, naming
  `run_with_registrations`. `khive1` stays reserved for custom send routes.
- `KhiveRuntime::seal_node_send` seals a node-addressed send through the installed route and takes
  the namespace token of the send; a request for another namespace, or labelled with a sender other
  than the token's actor, is refused as a sender binding mismatch, and a runtime without a route
  refuses it as disabled. An envelope the route returns
  for another namespace, logical message or recipient address is refused as a seal failure before
  anything is written.
- `tool.correct_source(tool, source, namespace)` changes the source of an existing registration in
  place and keeps its id, within the stored source's scheme. Only an active grant on the verb admits
  it. In one transaction it retires the namespace's live `allow` policies naming that tool exactly,
  and appends one `tool_registration_changed` and one new `tool_source_corrected` event. `ask` and
  `deny` rules stay live; grants pinned to the old definition stop matching, and `grants_inactive`
  counts them. `tool.register` still refuses a changed source, and its refusal now names this verb.
- `tool.restore(tool, namespace)` gives a retired registration back its identity: the same id,
  name, properties, tags and creation time, with `restored_at` recorded. Only an active grant on
  the verb admits it, and it refuses while a live registration holds the same name. In one
  transaction it clears the deletion, ends the namespace's unpinned grants on that name and
  appends one new `tool_registration_restored` event. Policies and grants retired with the row
  stay retired and are listed; a grant pinned to the row before the restore no longer matches.
- `KhiveRuntime::update_entity_if_unchanged_with_unit_writes` commits a guarded entity update with
  several events and guarded companion statements in one transaction. A companion that affects a
  different number of rows than prepared refuses the whole update as a conflict.
- `KhiveRuntime::restore_tool_registry_entity_with_unit_writes` clears a retired registry row's
  deletion with the same guards, events and companion statements in one transaction.
- `forms.load` takes `roles` on a field: the roles, from the term lists, of the subjects its lines
  may be about. A line binding the field that is about no subject, or whose subject holds another
  role, is refused as `field_role_refused`, naming the line, the field and the role, and nothing is written;
  `forms.add_item` with `same_as` and `forms.same` refuse such a line the same way. A field with no
  roles binds a line about any subject, as before. A reused field keeps its roles, a document that
  gives it other roles is refused, and `forms.add_item` and `forms.same` refuse `roles` on a new
  field.
- `tool.grant` takes `uses`, a positive integer, and the grant then allows that many runs. The
  count is stored on the grant as `uses_left`, and a counted grant is live only while `uses_left` is
  above zero, in `tool.check`, in the by-id grant check and in a namespace move's count of grants in
  force. `exec.run` spends one use in one writer transaction after its pre-launch checks pass, so a
  run refused by those checks spends none. A spent use is not returned, whether the run then fails
  before its process starts (materializing its tree, preparing its sandbox directory or profile,
  spawning) or after it starts. Of two runs racing for the last use, one runs and the other is
  refused with `grant_spent`, naming the grant. A spent grant keeps status `granted` with `uses_left` 0. `tool.check` reports
  `uses_left` and spends nothing, and `tool.deny` and `tool.revoke` keep the count. A grant
  decision sets the count: granting a denied request takes the `uses` that call passes, and a
  grant without `uses` is uncounted; a granted or revoked request cannot be granted again.
  `tool.correct_source` admitted by a counted grant spends one use in the transaction that changes
  the source, so the use and the change commit together; a refused or unchanged correction spends
  none, and a grant that is no longer live inside that transaction refuses it with `grant_spent`.
  A counted grant does not admit `tool.restore` or any `git` verb, none of which spends a use: such
  a git call is refused as `policy_denied`, and its receipt's policy reads `deny` from
  `counted_grant`, naming the grant. A decision consults an active grant before any policy row, so
  this holds where a policy row allows the verb too; revoking the counted grant leaves the policy
  row to decide.
- `tool.call(tool, args)` runs one registered tool for the caller. It records the decision
  `tool.check` gives as a `tool_check_decided` event before anything runs, and a `deny` or `ask`
  refuses with the decision and that event's id. On `allow`, a `khive:<pack>` row runs the verb it
  names through the verb registry under the caller's identity, so the gate checks that verb as it
  checks a direct call, and the reply is that verb's result unchanged. An `mcp:<server>` row runs
  its tool through the mount of that name and returns the mounted tool's result; a server with no
  mount is refused with `mount_not_configured`, and a tool the mount's pinned catalog does not list
  with `tool_not_in_catalog`, naming the mount. A mounted call that was sent to the server and ends
  in a timeout, a closed transport, or an unparsable or oversized reply may have been applied, so
  unless the tool is a read its error carries `outcome: "unknown"` and, for a counted grant, the
  grant id and `uses_left`, and it is recorded as `unknown`; every other end is recorded as
  `failed`. `exec:`, `skills:` and other sources, an unregistered name, and a verb that the row's
  own pack does not serve or no loaded pack serves are refused with a named code. A `namespace` inside `args` is refused unless it names the call's own namespace, and no key
  of `args` changes the actor the target runs as. A counted grant's use is spent before the
  dispatch and is not returned; of two calls racing for the last use, one runs and the other is
  refused with `grant_spent`. Under a counted grant, a target that decides its own grant (a `git`
  verb, `tool.correct_source` or `tool.restore`) is refused with `counted_grant_not_admitted`
  before any use is spent. A spend that fails in the store dispatches nothing, is recorded as
  `spend_failed`, and returns the store's error. Each call allowed at its decision appends one
  `tool_called` event, without the arguments or the result, whose error class and reason come from
  a fixed list, and a refusal after the decision names that event as `receipt_id`. In a `request`
  response the call's entry carries that event as `receipt: {"kind": "tool_called", "id": ...}`
  beside `result`, which stays the target's result, so `$prev` never resolves to the receipt. When
  the event cannot be written after the target ran, the entry carries `receipt: null` and a
  `tool_called_record_failed` advisory naming the decision event's id.
- `KhiveRuntime::update_entity_if_unchanged_with_unit_check` runs one `UnitCheck` inside a guarded
  entity update's transaction: one read built from the transaction's own clock, then at most one
  update that must affect exactly one row. A check that refuses, or an update that misses its row,
  rolls back the whole update, its companion statements and its events.
- `kkernel db move-namespace --source <ns> --route <class>=<target>` moves records out of one
  namespace by a route map, where a class is `note:<kind>`, `entity:<kind>`, `edge`,
  `edge:<relation>`, `atom` or `domain`. It applies the map to each configured backend in turn, or
  to the one `--backend` names, inside one transaction per backend, and reports per backend the
  subjects moved per route, the rows written and the rows left in the source. A class with rows in
  the source and no route, a note that belongs to a stream, or a row that would collide with one
  already in the target refuses the move before anything is written. The command stops at the
  first backend that refuses or fails, reports the later ones as not run and exits nonzero; the
  same command run again resumes, and a backend already moved reports zero. Every backend must be
  at this build's current schema; the command never creates or migrates a file. No verb reaches it.
- Project stores (ADR-226). A server loads the project stores its configuration registers and
  serves them beside its default store: the project registry names each project and its store,
  graph verbs take a project selector to read one project's store, and search fuses results across
  the selected projects. Serving projects is limited to maintainers for now. The projects pack
  verbs are not in this release (#7265, #7280, #7284).
- `exec.run` holds every caller to its own actor. A tool registration may declare network access;
  the declaration is registered and staged, and a run it does not cover is refused by name. An
  honoured networked tool runs under an outbound sandbox template that allows egress by name over
  IPv4 (#7204, #7210).
- `tool.grant` can bind a grant to one call's arguments, so it admits that call alone, and an
  approved call can be run again by its request id (#7197).

### Changed

- A write unit that rolls back now logs one warning with the index of the failed step and its
  storage cause. The reply still names only the failed statement, so the cause is in the server
  log and not in what the caller sees.
- `operation.open` and `operation.record` called with a namespace named write only that
  namespace and read the caller's default read set beside it (ADR-007, declared verbs), and their
  help says so with `reads_default_set`. An open that names the namespace to write in now finds a
  type published in a namespace the caller reads by default, and pins its namespace, id, version
  and digest in the operation. Before, such a call read the named namespace alone and refused the
  type as not found. A type published under one id in two namespaces of that read set is refused
  as `ambiguous_type`, naming both; name one as `type_namespace`.
- `git.pr_list` and `git.issue_list` now default to 100 platform entries instead of up to 1,000.
  Their optional `limit` accepts integers from 1 through 1,000; invalid values refuse
  `invalid_params` before a platform request. `truncated` reports whether more platform entries
  exist after that limit. Issue listings may return fewer rows because pull requests are omitted;
  both listings may return fewer rows because repeated numbers are removed.
- Connected comma-separated GQL MATCH queries now default to 8,192 visible binding
  tuples before grouping, `DISTINCT`, ordering or paging. Previously successful queries
  can now be refused with the cap and the observed lower bound. Operators can raise
  `KHIVE_GQL_MATCH_TUPLE_LIMIT` or set it to `0` to disable the limit (#6715).
- Writable runtime assembly with reduced-width peers fails if embedding model registration fails.
  The infallible Rust constructors `KhiveRuntime::from_backend` and
  `KhiveRuntime::from_backend_in_domain` panic in that case. Use their fallible counterparts to
  handle the startup error (#6680).

- `kkernel sync` selects models from `--config`, `KHIVE_CONFIG`, or config-file discovery,
  in that order. Invalid selected configuration fails before writes, including a file found
  by discovery. Sync carries verified entity vectors without inference and retires the old
  derived ANN state before publishing its replacement. The report adds `vectors_carried`,
  `vectors_embedded`, `vectors_missing`, and `previous_target` (#6702).
- `operation.open` and `operation.resolve` say why a type was not found. A `type_namespace` the call
  does not read is refused as `type_namespace_not_visible` before anything is read, and a type found
  in none of the namespaces the call reads is refused as `type_not_found`, naming the namespaces
  searched; both were `not found: operation type <id>` before. Each refusal ends with the way across
  two namespaces: a call that names a namespace reads that namespace alone, so a type is published
  with its namespace named and its operations are opened with none named. Neither refusal names
  anything a namespace the call does not read holds. The help of `operation.open` gives an example
  (#7238).
- The MCP server and the computer bridge use rmcp 3.12.1. The two advisory exceptions kept for rmcp 2.2
  (RUSTSEC-2026-0457 and RUSTSEC-2026-0462) are removed, as both are fixed from rmcp 3.9. A `tools/list` reply
  carries `resultType: "complete"` to a client on protocol version 2026-07-28, and the bridge's HTTP client
  sends no session header when it reopens an event stream that has no session.
- A mounted tool's error names in its details whether the request was sent to the server:
  `sent` is `true` once the request was written. An oversized response is refused with reason
  `response_too_large` instead of `invalid_response`, and it and an oversized request
  (`request_too_large`) carry `limit_bytes`, 4194304.
- `git.issue` returns at most 1,048,576 bytes of comment bodies per call (`comments_budget_bytes`),
  whole comments only, and `comments_next` names the comment to continue from; pass it back as the
  new `comments_from` argument. A comment larger than the budget comes back alone and whole, and no
  text is cut. `comments_truncated` is true when `comments_next` is set, and also when the listing
  ends before the platform's comment count is reached; `comments_next` is then null.
- `context` keeps the newest neighbours when more neighbours share a weight than `fanout` admits:
  within a stratum it orders by edge weight, then the record's stored `created_at` (newest first),
  then UUID. A superseded note is shown as its newest replacement the caller can read, with
  `via_supersedes` and `superseded`; its edge row still names the stored edge. A top-level
  `recency_incomplete` lists the expanded nodes where a group of equal weights may run past the
  read window. `neighbors` and its cursor keep the storage order.
- A `forms` verb that loads the forms graph now reads only the edges that leave a forms node,
  through an index seek by source id. Before, it read every edge of the forms relations in the
  namespace, so its cost grew with the whole graph rather than with the forms in it. The graph it
  builds, and every reply, is unchanged. `KhiveRuntime::list_edges_from_sources` is the new read.
- `tool.check`, `tool.describe`, `tool.list` with decisions and `tool.suggest` decide a registered
  tool with the stricter of its row's `side_effect` and its target's own class, and report that
  value as the decision's `side_effect`. A `khive:<pack>` row is `read` only when the gate
  classifies the verb as a read, and an `mcp:<server>` row only when that mount's configuration
  lists the tool with effect `read`; a verb the gate does not classify, or a server with no mount,
  counts as `write`. A row that claims `read` for such a target now gets `ask` from the default
  instead of `allow`. The stored row keeps the value its registrant wrote, and rows from other
  sources are decided as before.
- A `khive:<pack>` row is decided as `read` only for a verb that pack serves: a bare verb or a
  `stream.` verb under `khive:kg`, and a dotted verb under the pack its prefix names. A row naming
  another pack's verb counts as `write`.
- `help=true` lists under `identifier_resolution.resolution_modes` only the identifier modes the
  verb's own parameters use, where it listed all six on every verb. A verb with no identifier
  parameter gets an empty map; the three general rules are unchanged, and each identifier
  parameter's description still carries its mode's text. A batch of help reads no longer repeats
  every mode's text once per verb. `khive_runtime::pack::identifier_resolution_help_for` builds
  the object for a set of modes; `identifier_resolution_help` still lists all six.
- Every `tool.*` verb refuses a top-level argument it does not declare, before anything is read or
  written, as `<verb>: unknown parameter "<name>"; accepted: ...`, listing the arguments
  `help=true` shows for that verb. Before, an undeclared argument such as `trust_origin` on
  `tool.register` was ignored and the call went on with its default. `tool.unregister` and
  `tool.correct_source` keep their own refusals.
- `propose` help shows `metadata` on an `add_edge` changeset. The apply path already accepted it,
  checking and storing it as `link` does, but the help listed only `weight`.

### Fixed

- `operation.frontier` and `operation.check` called without `as_of` now read the history as of
  the time of the call, as their help says. They applied every record, so a variant pin or an act
  observed at a later time already counted.
- `memory.recall` no longer refuses a query of real words as meaningless because a word repeats
  its letters. A word counted as repeated when its distinct letters were under 40% of its letters,
  which refused words such as Mississippi and hex identifiers; it now also needs three or fewer
  distinct letters.
- `git.pr_list` and `git.issue_list` refuse invalid states and timestamps from the platform and
  return each number once when live page boundaries repeat rows. Their help explains that concurrent
  changes can still omit rows.

- Atomic write rollback errors from the graph and runtime use concise failure descriptions,
  keeping raw storage messages and conflicting key-holder identifiers out of replies (#6996).
- Forms loads keep one edge when a rule repeats a premise or conclusion, and warn when an item's
  kind disagrees with its field or choice-value binding. Lint recognizes fields and values used
  only by a printed rule. A required question and a `one_of` group on the same answer slot give
  one missing finding; groups spanning different answer slots retain their own finding.
- Lexical search matches canonically equivalent spellings. The text store writes each entity and
  note document's title and body in Unicode NFC and folds every query, short-token signal and
  `term_stats` term the same way, so the CJK compatibility ideograph U+F963 and its unified form
  U+5317 find each other, as do a decomposed `e` plus U+0301 and the precomposed U+00E9.
  Characters with no canonical equivalent stay distinct: simplified and traditional forms are not
  converted. Documents indexed before this release keep their stored spelling until written again:
  run `kkernel reindex --fts-only` in each namespace to rewrite its entity and note documents in
  NFC.
  The text store's `get_document` returns the folded text. `khive-db` depends on `icu_normalizer`.
- `tool.grant`, `tool.deny` and `tool.revoke` roll the decision back when reading the decided row
  back fails after the update, so a call that reports an error leaves the grant as it was. Before,
  the update committed while the call reported the error.

### Breaking (Rust crates)

- `khive_vcs::sync::SyncReport` gains four public fields and becomes `#[non_exhaustive]`.
  External Rust callers can read its fields. Struct literals fail to compile outside
  `khive-vcs`, and external struct patterns require `..` (#6702).
- `khive_types::event::EventKind` adds `ToolSourceCorrected`, `ToolRegistrationRestored` and
  `ToolCalled`, and `khive_types::event::EventPayload` adds
  `ToolSourceCorrected(ToolSourceCorrectedPayload)`,
  `ToolRegistrationRestored(ToolRegistrationRestoredPayload)` and `ToolCalled(ToolCalledPayload)`,
  so an exhaustive match must handle them. The variants are declared last, so no existing
  discriminant moves. `EventKind::ALL` holds 47 kinds.
- `khive_types::event::ToolCheckDecidedPayload` adds the public fields `registry_id` and
  `definition_digest`, so code that builds one with a struct literal must set them. An event written
  before reads both as absent.
- `khive_mcp::serve::MultiBackendRegistry` carries the claimed recipient-ingress authority in a
  crate-private field, so code outside `khive-mcp` can no longer build one with a struct literal.
  Build it with the `build_registry_for_multi_backend*` functions.
- `khive_pack_tool::policy::Decision` adds the public field `uses_left: Option<i64>`, so code
  outside the crate that builds a `Decision` with a struct literal must set it.
- `NodeSendRoute`, `NodeSealRequest`, `NodeSendRefusal` and `SealFuture` now live in
  `khive_runtime::channel_send`; `khive_pack_comm::node_route` re-exports them under the old paths.
- `CommPack::with_node_route` is removed. Install the route with
  `ServeRegistrations::install_node_send_route`, or, when building a runtime directly, with
  `RuntimeConfig::node_send_route.install` before the runtime is constructed.
- `RuntimeConfig` has a new public field, `node_send_route`; a struct literal that names every field
  needs it (`..RuntimeConfig::default()` or another constructor covers it).

## [0.25.0] - 2026-12-01

### Added

- `gtd.assign` takes `properties`, written with the task in one transaction, so a task never
  exists without them. A field the verb takes as a parameter, or a reserved key, is refused there,
  and a keyed replay must carry the same values.
- `comm.inbox` and `comm.thread` project `tags` in `fields`: the sender's tags, or `null` on a
  message sent without tags. The field was refused before, and `labels` reads a different property.
- `gtd.transition` takes `expected_version`: a task now at another version is refused with
  `reason=version_conflict` and both versions, and nothing is written. The reply carries the task's
  `version` after the call, and every lifecycle write is now fenced on the version it read.
- `list` returns `full_id` beside `id` on every row, for every kind and page form. Agent
  presentation shortens `id`; `full_id` stays the whole UUID, so a listed row chains into `get`,
  `update` or `link` without a second lookup.
- `forms.resolve` takes an optional `form` (id, `form_id` or `form_id@revision`). With it, a printed
  label counts only when that form prints it, each hit's `forms` lists only that form, and the reply
  names the form; a wording two forms print for two fields resolves to one field per form. Names
  and aliases count as before, and a form that is not loaded is refused.
- `tool.policies` pages past its listing limit: `after` (`""` to start, then each page's
  `next_after`) walks every policy row once, newest first, with the actor filter applied on every
  page; the last page returns `next_after: null`.
- `comm.topic_open`, `comm.post` and `comm.topic_members` add forum topics: a named thread in one
  namespace whose numbered posts reach every current participant. Posts are numbered without gaps,
  a post never commits against a stale member list, and a caller key replays a post. Generic note
  writes cannot forge or change a post, and `comm.reply` and `comm.send` refuse a topic thread. A
  slug of 8 or more hex digits alone is refused, as `comm.thread` reads it as a message id prefix.
- `comm.topics` sweeps the caller's forum topics for posts by other participants numbered above
  its read cursor, and `ack=true` acknowledges what a sweep returned. Marking a post's inbound copy
  read moves the same cursor, which is a high-water mark: a lower post left unread stays unread in
  the inbox but is no longer swept. `comm.thread` reads a topic by id or slug in number order and
  pages it with `after_number`.
- A Telegram send to `telegram:<chat>/<topic-slug>` goes to a forum topic of that chat. The first
  send creates the topic, named by the title of the comm topic of that slug when one exists, and
  binds it to the sending actor; later sends reuse it. When a comm topic of that slug exists, only
  one of its current participants can cause that, and another sender's note fails with that
  reason. A refused creation fails the note with Telegram's refusal and sends nothing, and a blank
  title names the topic by its slug. A send retried after a failed binding binds the topic already
  created for it. A message posted in a bound topic reaches the actor that bound it: in the thread
  of the comm topic of that slug while that actor is one of its current participants, and with no
  thread when no comm topic of that slug exists. When the comm topic exists and the binding actor
  is not a participant, and in unbound topics and General, the default inbound actor receives it.
- Rust channel adapters can implement `Channel::poll_page_with_interruption` to return a
  settled page and its interruption together in a `ChannelPollAttempt`. The default
  implementation delegates to `poll_page` (#6779).
- Rust hosts can clone a `ChannelRegistry`, use `try_register` to receive a
  `DuplicateChannelRegistration` error, and combine registries with `with_registrations`.
  The runtime exposes `ChannelSendRoutes::with_registrations`, `ChannelConfigValidators::with_registrations`,
  `channel_send::NODE_ADDRESS_PREFIX` and `channel_send::builtin_address_prefix` (#6753).
- `brain.auto_feedback` accepts up to 100 judgments in `items` and commits them in one transaction.
  Receipts follow input order. Batch policies authorize the envelope and each item. Member storage
  failures report their position before a write or after confirmed rollback (#6800).
- `gtd.tasks`, `gtd.next`, `memory.recall` and `session.list` accept optional `fields`
  to select from each verb's closed row field list. Selection controls canonical chain
  values and preserves page metadata, requested nulls, empty values and full UUIDs
  across presentation and formatting. Recall retains actual serving diagnostics (#6694).
- `kkernel mcp --read-only` and the `[mcp].read_only` setting restrict a stdio bridge to reviewed
  native reads. The bridge checks the entire request before forwarding it and serves standalone
  `verbs()` from its native catalog (#6708).
- `apply_changeset` applies an entity restore, the inverse of a soft delete, and restores the
  entity's keys and aliases. If any key is taken, it returns `restore_key_conflict`, names every
  taken key, and writes nothing from the change set. It still refuses note and edge restores
  (#6886).
- `operation.frontier` reports `input_missing` for each value an owed step requires that no record
  holds, in place of the act it owes. The item lists the places that state the field of a subject
  in the requirement's slot: every loaded document type and system, in the order of the
  namespace's newest `source_order`, then the rest by name. `stated_in_part` lists the lines that
  state a parent of the field. The frontier names the source order and the form revisions it read.
  `operation.define` publishes a `source_order` (`version`, `places`) and refuses a place that is
  not a loaded document type or system (ADR-222 Amendments 1 and 2).
- `operation.frontier` reports which rule and alternative activated a step, with the record
  sequences that support it. The evidence appears on the step row and its owed acts (#6894).
- Operation types can define named conditions that rules, requirements and other conditions
  reference. The frontier lists which conditions hold, including the held and unheld identities
  of a repeating slot. Activation evidence includes the records read through a condition
  (ADR-222 Amendment 5, #6894).
- Operation rules can hold an asked act for a named owner or block it until a requirement holds.
  The frontier shows the deciding rule, its record evidence and the matched requirement items.
  An act recorded while held still counts (ADR-222 Amendment 6, #6894).
- `operation.check` reports, as of a time, each fact recorded before an act of a step that the
  type's facts entry names in `after` (`fact_before_step`), compared per asked unit of the step,
  and per identity when the fact is about one. `operation.define` takes `after` on a facts entry
  and refuses a step the type does not declare, an empty list, or a step named twice.
  `operation.frontier` is unchanged (#6892).
- `operation.frontier` reports `document_missing` for each document a form requires that no
  `document` record holds, when a step acting on that form's document type has no act yet. A
  line requires a document when its necessity is `required` or `at_least_one_row`, or `one_of`
  with no line of its group met, as `forms.check` reads it; an `optional` line does not. A
  document type the frontier must read that the forms pack does not return is refused
  (`unknown_document_type`). The
  item names the requiring line of the form revision loaded last, the steps that lead to it, and
  the slot whose `issuer_classes` hold the required type's issuer class. An owed act of the step
  that issues that document is carried in the item as `issued_by_step`. `operation.record` takes
  `document` records. `operation.define` takes `document_type` on a step or step type and
  `issuer_classes` on a slot. It refuses a document type the forms pack has not loaded
  (`unknown_document_type`) and a class given twice (`duplicate_issuer_class`).
  `forms.neighbourhood` lists, under `requires` on a document type, the requiring lines of the
  revision of each of its forms loaded last, each with its id (`line`), its subject (`about`) when
  it has one, and the group of a `one_of` line (ADR-222 Amendments 8 and 12, #6892).
- `operation.define` takes `documents_required: true` on a step or step type that gives
  `document_type`, and refuses it without one (`invalid_document`). A unit of such a step with no
  act is held back while a requiring line of its document type gives `document_missing`: the
  frontier lists it as `act_blocked` with `documents_unmet` (`document_type`, `line`, `supplier`
  per line), groups it under those suppliers, and reads the step as `blocked` when every asked
  unit without an act is held back. An act recorded on a held unit still counts (ADR-222
  Amendment 9).
- The operation pack keeps, for every record written by `operation.open`, `operation.bind` or
  `operation.record`, the actor whose call wrote it, in a table of its own outside the payload and
  its digest. Each entry of `recorded` in the reply of `operation.record`, and the reply of
  `operation.bind`, names it as `recorded_by`; a replay names the actor of the first write, or
  null for a record written before actors were kept. A `fact_before_step` finding of
  `operation.check` names `recorded_by` in `fact` and in `act` (ADR-222 Amendment 11).
- A requiring line whose document type has an issuer class that a slot of the operation type
  holds is met only by a `document` record whose `issued_by` is an identity bound to that slot
  as of the read; while the slot is unbound no record meets it. Records of the type that do not
  meet the line are listed on its `document_missing` item as `unattested`, each `{sequence,
  issued_by, recorded_by}` in sequence order, and a `one_of` line is met through its group only
  by a line met this way. A document type with no issuer class, or a class no slot holds, is
  met by any record of the type as before (ADR-222 Amendment 11).
- `forms.check` lists each line of the checked forms that requires a document attached in
  `requiring`, each `{form, revision, line, item, document_type, necessity, about?, group?,
  asked}`: `line` is the line's id, `about` its subject, and `asked` is decided by the same rules
  that ask the other lines. It is a listing: it gives no finding and `consistent` does not read
  it (ADR-222 Amendment 12).
- `operation.frontier` reports `value_missing` for each required form line that no fact of the
  operation answers. Each form revision the frontier reads is checked once with `forms.check`,
  answered by the operation's latest facts: a fact about an identity bound to a subject's slot
  answers that subject at the identity's row. The item names the field, the line, the subject,
  its slot and identity, the steps that lead to the form, and the supplier: the slot the line's
  `known_to` subject fills or, for a line with no `known_to`, its `filled_by` subject's; a
  subject that fills no slot is named as `{subject}`. It carries `fact_declared: false`
  when the type's `facts` do not take the field for that slot (ADR-222 Amendment 12).
- A form line the form's rules do not ask, or whose subject's slot is unbound or unresolved,
  gives no `value_missing` and no `document_missing`, holds no step back and is no member of
  its `one_of` group. `operation.frontier` counts each such line once in `lines_not_asked`
  (`rule`, `optional_slot_unbound`) or `lines_waiting` (`slot_unbound`, `subject_unresolved`,
  `line_without_field`, `row_unbound`). A required slot left unbound that such a line waits on
  gives one `slot_unbound` item, holding the steps that lead to the form. A requiring line is
  no longer taken as asked whatever the form's rules say (ADR-222 Amendment 12).
- `operation.frontier` counts a requiring line that the form asks and that owes no document, one
  whose necessity is `optional` or that states none, in `lines_not_owed` (`optional`,
  `no_necessity`) while no `document` record of its type meets it. Such a line gives no
  `document_missing` and holds no step back (ADR-222 Amendment 13).
- `forms.neighbourhood` shows an item's `filled_by` in a form's outline.
- `forms.load` keeps a relation to a form that is not loaded yet as `relations_pending` on the
  loading form, shown by `forms.neighbourhood`, and writes it when that form loads, counted as
  `relations_completed`. A pending relation without a revision is written by the first revision
  loaded. A symmetric relation both documents state is written once. A relation to the form itself
  or to a form id with several loaded revisions and none named is not kept, with a warning (#6863).
- `forms.load` takes `narrows` on a field: the one ordinary field of the same value type, loaded
  before or listed earlier in the document, whose values include every value of this one. The load
  holds it as a contains edge from the broader field. A narrows naming the field itself, a field
  the document leaves undecided, a general wording, several fields, a field of another value type,
  a second broader field or one that would close a cycle is refused and writes nothing, and the
  same narrows given again writes nothing; `forms.add_item` and `forms.same` refuse it.
  `forms.neighbourhood` on a field gives the field it narrows as `broader` and the fields that
  narrow it as `narrower`, and `general` lists only general wordings. `operation.frontier` follows
  the chain of broader fields, nearest first, for `stated_in_part` (ADR-223 Amendment 1).
- `operation.record` takes `observation` items: a status word the operation type declares, who
  made the statement, and optionally an identity, a check and a text. A check result is an
  observation that names a check the type declares and one of that check's results. An operation
  type declares `status_words`, `checks`, `requirements` and `reopens`, and `operation.define`
  refuses requirements that do not hold together. `operation.frontier` reports each requirement
  unmet, with the records it cites, or unknown, with what it looks for, and each fact older than
  its requirement's `max_age` as `fact_stale`. A status word named in `reopens` voids the acts it
  lists, and the step is owed again. Requirements and status words are nodes of the working type
  graph, and a type without requirements keeps the digest it had (ADR-222 Amendment 3).
- An operation type may declare the facts it takes as `facts: [{field, slot?, json_type}]`.
  `operation.record` then refuses a fact about an undeclared field or subject as
  `unknown_fact_field` and a value of another JSON type as `fact_json_type_mismatch`, with nothing
  of the call written. A fact whose field differs from a declared one only in case or spacing is
  refused naming the declared spelling. `operation.define` refuses such a type when a rule,
  requirement or step reads or writes a fact it does not declare, and a field declared twice about
  one subject as `duplicate_fact`. A type without `facts` keeps the digest it had (ADR-222
  Amendment 4).
- `operation.define` writes the working type graph after each publish: a kg node for each
  operation type, slot, step type and requirement, keyed as ADR-222 Amendment 2 A2.10 gives, with
  `contains` edges between them and `links_to` edges to the forms pack's fields. A node shows the
  highest published version whatever order the versions arrive in, a dropped slot or requirement
  is removed, and every define derives again the graph of each id it names, so a failed write is
  healed by the next define. The reply's `graph` names, per id, `written`, `unchanged` or `failed`
  with the reason; the publish stands whatever the graph write does. `known_as` gives an operation
  type, a step type, a slot or a step names in other vocabularies. Each step listed on a `pins`
  edge carries the version and digest it pins. The operation pack now requires the `kg` pack and
  does not load without it.
- A `[git_write]` actor row takes `identity_proof`. With `installation`, the pull request verbs
  prove the credential's account by the GraphQL `viewer` login, which a GitHub App installation
  credential can read, in place of `GET /user`, which refuses that credential. The login must
  still equal `platform_identity`. Absent or `user` keeps the `GET /user` read. Push and fetch
  read no account and work with either credential. `RemoteTransport::viewer` is the read; a
  transport that does not implement it refuses it as unavailable.
- The workspace mirror accepts an optional per-file byte limit,
  `KHIVE_MIRROR_WORKSPACE_MAX_FILE_BYTES`. Unset keeps today's behaviour (no
  limit). A file over the limit is not committed: the pass reports it in
  `MirrorPassSummary::oversized_files` with its masked path and the bytes
  observed (a lower bound), and its cursor is unchanged. An invalid value is
  refused as `WorkspaceMirrorConfigError::InvalidMaxFileBytes`.

### Changed

- `forms.load` of a form revision already loaded in the namespace from a document with another
  source digest refuses as `form_revision_source_mismatch`, naming both digests, and writes
  nothing; it answered "already loaded" before. The same document, its digest compared without
  regard to case, still answers "already loaded". A changed document loads under a new revision.
- A `not_activated` entry of `operation.frontier`'s `not_asked` gives `rules`: each active
  `activate` rule of the step, by its index in the type's rules, with each alternative of its
  `when` and the fact terms of that alternative that do not hold because no fact is held for the
  unit (`absent`, each `{field, slot?}`). An alternative missing no fact is kept with `absent: []`
  (#7042).
- `operation.frontier` names, as the evidence of a step term, the first live act of the unit in the
  order records apply, the act `operation.check` already used. It named an act naming no identity
  ahead of an earlier act naming the unit for a slot that does not repeat, and the lowest sequence
  for a unit with no identity. Which units are done is unchanged (#7078).
- `operation.frontier` reports a `one_of` group that no record meets as one `document_missing`
  item, and a step it holds back as one `documents_unmet` entry, where each line of the group gave
  one. The item's `line.members` lists the group's asked lines in printed order, each with its
  document type and supplier, and the item takes its type, line and supplier from the first. An
  owed issue act is carried on that member's entry. Grouped by supplier, the item sits under each
  member's supplier. A group whose every asked member waits on a slot is counted once in
  `lines_waiting` (ADR-222 Amendment 13).
- The default Agent JSON display of `memory.recall` shows each hit as `id`, `full_id`, `content`,
  `name` and `score`, with `source_id`, `breakdown`, `degraded`, `degraded_reason` and `truncated`
  when present. The other row keys, such as `rank_score`, stay in the value a chain reads through
  `$prev` and can be selected with `fields`. Verbose presentation and the auto and table formats
  still show full rows. When `fields` omits the first hit's UUID and profile attribution, the
  Brain dispatch hook still receives them (#6694).
- `operation.record` refuses an act on a step whose required slot nobody has bound as
  `act_slot_unbound`, where it used to record the act and read the step done. A binding earlier
  in the same call counts (#6899).
- `operation.bind` and `operation.record` read only existing binding payloads when checking
  identities and use the operation's sequence index to find the next record number (#6899).
- `operation.frontier` reads the source order and the forms pack only for the inputs the
  records leave missing. When none is missing it reads neither, and the reply's `source_order` is
  null and `form_revisions` is empty (#6948).
- Listing memories with supersession filtering now checks edges only for candidates that pass the
  note filters. For one namespace, the next internal page starts after the last row of the previous page (#6797).
- The Lean extractor recognizes parent projections across differences in declaration-kind case
  and surrounding whitespace. A projection back to its own parent retains its reference edge
  and omits the self-referential parent edge (#6749).
- The secret gate scores recognized form references using all of their caller-supplied fields.
  This admits ordinary form keys beside a key label while preserving whole-value and URL
  credential checks (#6863).
- `forms.replay` refuses a node whose supplied key is not the content key its type and
  properties make, as `replay_key_mismatch` naming the node, the supplied key and the recomputed
  one. It refuses a form's `relations_pending` entry that `forms.load` would not keep: one that
  is not a relation between forms (`competes_with`, `composed_with`, `precedes`, `depends_on`)
  with the form it waits for. Either refusal writes nothing. A load that completes pending
  relations leaves an entry it cannot write pending with a warning, in place of refusing the
  load (#6863).
- On a shared host, `comm.quiet` requires the authenticated operator. Renewals have a
  15-minute continuous cap and background work gets 60 seconds before a new quiet window.
  `comm.health` reports `quiet_retry_at` and `quiet_refusal_reason` when the cap blocks
  renewal (#6563).
- Writer attempt logging allows up to 64 MiB of `writer_attempt` rows each time the
  sink opens its target. A regular file already at the sink path is rotated away before
  the open, so each such open starts a new file; a FIFO, symlink or device at the path is
  opened as it is. Loss summaries include omitted attempts, and graceful close attempts
  to write any pending summary (#6770).
- Field-limited Knowledge vector purges seek each distinct model-key spelling once on the
  provenance primary key, then delete same-namespace provenance using indexed model and
  subject keys (#6781, #6801).
- The writer sink lets attempts use up to 768 of its 1,024 queue slots, reserving
  the rest for failures and other diagnostics. `sink_error_summary` adds
  `dropped_by_kind` and retains the aggregate total (#6774).
- `forms.same` and `forms.split` refuse a new field name that already names a live field as
  `field_name_taken`, and `forms.same`, `forms.split`, `forms.add_item` and `forms.load` refuse one
  that another field keeps but no longer answers to as `field_name_taken` with `was a name of
  field` and that field's name (#6863).
- `forms.split` refuses a shared wording that also names another live field as
  `shared_wording_ambiguous` (#6863).
- `forms.same` and `forms.split` refuse an item that already means a field as
  `item_already_bound` (#6863).
- `forms.same`, `forms.split` and `forms.add_item` refuse binding to or splitting a general field
  as `field_is_general` (#6863).
- A forms write that loses to concurrent writes on three reads of the namespace in a row is
  refused as `forms_write_contended`, naming what the last attempt lost on and, for a wording, the
  wording and the id of the field holding it where the caller may see entity keys. Nothing is
  written (#6863).

### Fixed

- A read-only stdio bridge refuses a plan request it cannot annotate, with the same read-only
  reason, where it would have panicked on a plan that is not a JSON object (#7058).
- Concurrent `forms.load` calls create at most one form entity per revision in a namespace (#6863).
- `operation.frontier` names the owed step that issues a missing document type as
  `issued_by_step` on every `document_missing` item of that type and supplier, where it named it
  on the first item only and a second line requiring the same type gave its item without it
  (#7081).
- `forms.load` of a revision that is already loaded stakes the revision's claim when the form
  holds none, as a revision loaded by 0.24.0 does, and still answers that it is already loaded
  (#7093). A revision that 0.24.0 loaded and that is not loaded again keeps no claim: no read
  stakes it.
- Concurrent `forms.load`, `forms.add_item`, `forms.same` and `forms.split` calls give a wording to
  at most one field in a namespace. A field claims the key `forms/wording/<folded wording>` for its
  name and each alias when a forms write gives it that wording; a general field claims none. A
  call that loses a claim to a concurrent write writes nothing, reads the namespace again and
  answers as a later call would. A wording whose claim another field keeps is not added as an
  alias, with a warning. Fields written before this release hold no claim and are still refused
  by the check on the namespace as read (#6863).
- Concurrent `forms.load` calls create at most one document type per `document_type_id` and at
  most one issuer per folded name in a namespace. A new document type claims
  `forms/document_type/<document_type_id>` and a new issuer claims `forms/issuer/<folded name>`,
  also when `forms.replay` rebuilds one; a load that loses a claim writes nothing, reads the
  namespace again and links its form to the one that won. A document type or issuer written before
  this release holds no claim; a load still finds it by reading the namespace (#7102).
- `forms.replay` claims the name and each alias of every field it rebuilds, as `forms.load` does.
  It writes fields only into a namespace that holds none, refusing as
  `replay_namespace_holds_fields`, and refuses a document in which two fields answer to one wording
  as `replay_wording_shared`. A refused replay writes nothing (#7095).
- A forms write refuses at once, as `field_name_taken`, a wording whose claim an entity other than
  a field holds, or a field that already answered to it when the write read the namespace, and
  drops such a wording as an alias with a warning, where it read the namespace again three times
  and answered `forms_write_contended`. `forms_write_contended` names a row the write lost on by its
  entity id only to a caller that may see a wording's holder, and `forms.split` claims no wording
  for a name that folds to nothing (#7095).
- Concurrent `forms.same` and `forms.split` calls bind an item to at most one field. Every bind
  writes the item, recording the verb as `bound_by`, against the values it was read with, so a
  call that read the item before another bound it writes nothing and then answers
  `item_already_bound` (#6863).
- `forms.neighbourhood` lists only asking lines in a field’s `asked_by` and `asked_of` and in the
  fields asked of a subject or role. Stating lines remain available under `stated_by` (#6892).
- The audit events reference now states that every unattributed client shares the
  `anonymous:local` actor, so a default event-page read by one can return working
  directories reported by another in a visible namespace. Which rows a caller reads is
  unchanged (#7026).
- Writer timeout logs share a 256 MiB directory cap. The background writer evicts rotated logs
  and live logs left by exited processes, oldest first, and preserves the live files of running
  writers (#7035).
- An indexing failure during keyed entity creation could briefly expose the entity or key
  claim. The entity, key claim, and required indexes now commit together (#6879).
- After an IMAP body fetch times out, the daemon delivers and durably checkpoints the
  settled prefix, then retries from the timed-out UID. The existing error messages in
  `comm.health` and poll failure events include the UID and UIDVALIDITY (#6779).
- `operation.record` refuses a call of more than 1000 items as `too_many_items`, and a fact whose
  value is more than 8192 bytes as JSON as `fact_value_too_large`. A refused call records nothing
  (#6899).

### Breaking (Rust crates)

- Complete Rust literals for `khive_mcp::args::Args` and `khive_runtime::KhiveConfig` now require
  `read_only` and `mcp` respectively. Use `false` and `Default::default()` for ordinary clients
  (#6708).
- `VerbPresentationPolicy` adds `RecallCompact`; update exhaustive Rust matches (#6694).
- `RuntimeConfig` adds the public `quiet_operator` field. Code that constructs it with a
  complete struct literal must supply the field (#6563).
- `GitWriteActorConfig` adds the public `identity_proof` field. Code that constructs it with a
  complete struct literal must supply the field; `Default::default()` keeps the `GET /user` read.

## [0.24.0] - 2026-11-28

### Added

- `neighbors` takes `projection="full"`: each neighbor carries the record fields plus its
  `properties` and `description` and the edge's metadata as `edge_metadata`, so one call answers
  what took a `get` per neighbor.
- `search` accepts `follow=<relation>`: each hit carries `followed`, the targets its outgoing
  edges of that relation reach, so a search for a wording returns the concept it names in one
  call. Targets are read with the same visibility as `neighbors`; more than 100 targets per hit
  sets `followed_truncated`. A multi-backend search refuses it.
- `gtd.tasks` accepts `compact=true` for smaller task pages with description lengths. Compact
  pages use the same filters, task order, and continuation as full pages (#6914).
- `git.issue` reads one issue of a configured repository: its title, state, author, dates, label
  names, whole body and comments in platform order, one hundred to a page for at most ten pages,
  with the platform's comment count and whether fewer were returned. It says whether the number is
  a pull request. Terminal escapes and control and format characters are removed from the text and
  `text_altered` says when that changed anything; the text is returned as untrusted data. It is a
  read: a `[[git_write.allowed]]` row with `access = "read"` admits it, and it writes no receipt.
- `operation.resolve` says which slot of an operation type each subject of a loaded form fills: by
  a recorded decision, by kind, role and qualifier, by a relation to a subject in another slot, or
  carried by a subject that has a slot. A subject with more than one candidate is undecided, and
  one nothing reaches has no slot. `operation.decide` records, with a reason, that subjects fill a
  slot or are not of the type; decisions are kept beside the type, never changed, and keep
  applying while their subject and their slot exist. A slot may now name a kind, a role, a
  qualifier or a relation to another slot, and `operation.define` refuses a term the namespace has
  not loaded, so the operation pack is selected beside `forms` and `kg`.
- `forms.terms` lists the loaded terms with their aliases, and `forms.subjects` lists the subjects
  of one form revision. A term may carry aliases, and two more term lists, `counting_qualifiers`
  and `carrying_relations`, sit beside kinds, roles and relations.
- `operation.define` publishes step types on their own, and a step of an operation type may pin
  one by id and version. A step may name the values it requires and produces and take a value
  another step produces; a step that requires a value comes after the step that produces it.
- The `forms` pack records what kind of document each form revision is. A `document_type` node
  (`id`, `name`, `origin` of `applicant`, `third_party` or `work`, optional `issuer_class`)
  contains its revisions; `forms.load` takes it as `document_type` and mints one, marked `minted`,
  for a form that declares none, and a later declaration replaces the guess. An item's `relation`
  says whether it asks for its field (the default), states it (a value printed on every document
  of the type, which `forms.check` never asks and which an answer cannot fill) or requires an
  attached document of a loaded type other than its own. `forms.lint` lists minted types and forms
  no type contains, without counting them against `clean` (#6892, ADR-223).
- `forms.load` declares an outside system the way it declares a document type:
  `document_type` with `system: true` in place of an `origin`. Every line of a system's record
  states its field; an asking or requiring line on one is refused at `forms.load` and
  `forms.add_item` (#6904, ADR-222 Amendment 1).
- `forms.neighbourhood` takes a document type as `document_type:<id>` and gives its node whether
  the type is a system and the forms it contains. On a field it adds `stated_by`: every line that
  states the field, with its document type, form, revision, subject and role (ADR-222 Amendment 2).
- `forms.load` takes `known_as: [{vocabulary, name}]` on a field and holds each name as the key
  `forms/<vocabulary>/field/<name>` on the field, written with the load. A name another field
  holds in the same vocabulary is refused, the same name in another vocabulary is accepted, and a
  vocabulary named after an operation node type is refused (`reserved_vocabulary`). Export and
  replay keep the names (ADR-222 Amendment 2).
- `git.pr_list` and `git.issue_list` list the pull requests or issues of a configured repository
  in the requested state (`open` unless `closed` or `all` is named), newest created first, one
  hundred to a page for at most ten pages, and say in `truncated` whether more matched.
  `git.issue_list` omits the pull requests the platform lists among issues and counts them.
  Hidden characters are removed from titles, refs, labels and logins and `text_altered` says so;
  the text is returned as untrusted data. Both are reads, admitted by a row with
  `access = "read"`, and write no receipt.
- The runtime adds a caller key to an entity that already exists (`add_entity_key`, and
  `entity_key_add_plans` for a caller that joins the add to its own atomic unit), under the rules of
  a keyed create: the same limits and secret scan on the key, the same uniqueness per namespace and
  base kind, `key_conflict` against another live holder, and nothing written for a key the entity
  already holds. An add to a deleted entity is refused as `entity_deleted` and to a merged-away one
  as `entity_merged` (ADR-221 Amendment 1).

### Breaking (Rust crates)

- `khive_storage::scope_request_correlation` and `khive_storage::current_request_correlation`
  are now `khive_storage::scope_request_id` and `khive_storage::current_request_id`. These names
  match `request_id` in daemon frames and writer attempt rows (#6773).

## [0.23.0] - 2026-11-26

### Added

- The `forms` pack (`khive-pack-forms`) stores printed forms as a typed graph: the issuer, each
  form revision, its sections and items, the field each item means, the allowed values of a choice
  field and the rules printed on the form. One field stands for one meaning however many forms print
  it and however they word it. Ten verbs: `forms.load`, `forms.add_item`, `forms.same`,
  `forms.split` and `forms.replay` write, each in one transaction that writes nothing when refused;
  `forms.resolve`, `forms.neighbourhood`, `forms.check`, `forms.lint` and `forms.export` read. An
  export replayed into an empty namespace exports identically. The pack is selected by name beside
  `kg` and is not in the default pack set (#6858).
- `bridge.share` sends named files under the `[share]` root of the caller's configuration to a
  share target, as blobs and one tree, and shares that tree with a receiving actor there through
  the target's `computer.share`. The `[share]` table names the root, the per-file, total and
  file-count limits, and its `[[share.targets]]` (`name`, `url`, `key_file`, `call_timeout_s`);
  without the table every share is refused. The stdio bridge and `kkernel exec` answer the verb;
  the daemon never sees it, a file's bytes or a target's key (#6850, #6852).
- `git.check_log` reads the log of one completed check run of the platform's own runner, named by
  the id `git.pr_state` returns, into the blob store, bounded from its end at
  `KHIVE_GIT_CHECK_LOG_MAX_BYTES` (8 MiB unless set). It returns the content reference, the last
  lines inline and whether anything was dropped. Terminal escapes and control characters are
  removed, and the credential is replaced again after that cleaning (#6851, #6853, #6857).
- `git.branch_delete` deletes one local branch whose tip equals `expected`, in one
  compare-and-delete. It refuses a branch that any worktree has checked out or that is the head of
  an open pull request, and it never deletes the remote branch (#6856).
- A `[[git_write.allowed]]` row may set `access = "read"`: it names no branches and admits only
  the git verbs that change neither the repository nor its remote (`git.checkout`, `git.diff`,
  `git.reconcile`, `git.status`, `git.log`, `git.gates`, `git.pr_state` and `git.check_log`). A
  row without `access` stays a write row (#6847).
- A `[git_write.repositories."<path>"]` entry may set `author = { name = "...", email = "..." }`;
  `git.commit` in that repository then uses it as author and committer in place of the calling
  actor's identity. The actor's row still authorizes the call and pushes still present the
  actor's credential. A name or email that is empty or holds a control character or an angle
  bracket refuses at load (#6855).
- `create` with `items` returns `full_id` beside `id` in every successful result, so agent output,
  which shortens `id`, still carries a whole UUID for verbs that take no prefix (#6864).
- `tool.list` accepts `after` and returns `next_after` for stable paging; offset paging is
  unchanged (#6859).
- `tool.policies` accepts `policy_id` (#6859).
- `tool.list` accepts `source` (exact) or `source_prefix` (case-sensitive prefix) to keep only
  registrations from that source, and `include_decision=true` with an optional `actor` to return
  each row's `decision` as `tool.describe` reports it (#6869).
- `memory.recall` accepts `prefer_tags`: memories carrying any of those tags rank first and the
  others fill the remaining places (#6867).
- `memory.recall` accepts `label`, a caller tag kept on the recall's `recall_executed` event, and
  `brain.event_counts` counts those recalls by label in `counts_by_label` (#6866).
- `propose` accepts two edge changesets: `retire_edge` (`source`, `target`, `relation`)
  soft-deletes the live edge with that key when the proposal is applied, and `supersede_edge`
  (`old`, `new`) retires the old edge and adds the new one in the same apply (#6868).

### Changed

- A link refused because its endpoints do not fit the relation now lists every endpoint pair the
  relation admits, from the base allowlist and from the loaded packs' rules, in the runtime's
  refusal and in the kg `link` verb's message (#6858).
- `git.checkout` keeps a tracked symbolic link as a mode 120000 entry whose blob is the link's
  literal target (#6854).
- `kkernel exec --ops-file` reports `response_budget_refused` and exits non-zero when any op was
  refused for the response budget; the error and the help state that the budget is per chunk. A
  script that relied on exit 0 in that case now sees a failure (#6860).
- The `apply_changeset` help shows an envelope line and an operation line, the `neighbors` help
  lists the fields each projection carries, and the `kkernel exec --ops-file` help says the stdout
  summary holds no per-op results (#6864).
- An unknown `entity_type` refusal ends with a hint: entity types come from the loaded packs and
  cannot be declared per store yet, so a domain-specific type goes in properties or tags (#6871).
- `tool.unregister` says the name is retired for good: its help states that the name cannot be
  registered again in the namespace, and both of its answers carry `name_retired: true` (#6871).

### Fixed

- `session.list` retains `sessions: []` on empty pages in Agent presentation (#6696).
- A routed computer call that fails before connecting (a name that does not resolve, a refused
  connection, a failed TLS handshake) is reported as not sent, and a computer that answers a
  request with JSON that is not a JSON-RPC message is refused as an unusable answer that may have
  run (#6846).
- `tool.check` screens an `mcp__plugin_<name>_<name>__<callable>` id by component, ending false
  credential refusals (#6859).
- `context` lists a neighbor that several anchors reach under each of those anchors; before, only
  the first anchor to reach it listed it (#6865).

### Breaking (Rust crates)

- `khive_runtime::KhiveConfig` gains the public field `share`,
  `khive_runtime::engine_config::GitWriteEntryConfig` gains `access`,
  `khive_runtime::engine_config::GitWriteRepositoryConfig` gains `author`, and
  `khive_pack_git::write_policy::GitWritePolicyEntry` gains `access`. A struct literal must set
  them (#6847, #6852, #6855).
- `khive_runtime::ConfigError` gains the variant `InvalidShareConfig`; an exhaustive `match` needs
  an arm for it (#6852).
- `khive_types::ProposalChangeset` gains the variants `RetireEdge` and `SupersedeEdge`; an
  exhaustive `match` needs arms for them (#6868).
- `khive_storage::EntityFilter` gains the public field `property_prefixes`; a struct literal must
  set it (#6869).

## [0.22.0] - 2026-11-23

### Added

- A `[computer]` table sends a caller's command verbs to one khive computer (ADR-220). It names
  the computer (`name`, `url`), a `key_file` that is read only when a routed operation needs the
  key, the packs to route (any of `computer`, `exec`, `git`, `code`, `workspace`, `blob` and
  `tool`) and `call_timeout_s` (default 3700, at most 7200); `[actor].computer` must name the
  same computer. With the table, the command-running packs (`exec`, `git`, `code`, `workspace`,
  `tool`) never dispatch on the store's machine: a listed pack is routed and an unlisted one is
  refused with `runs_on_computer`. Only the bridge that resolved the caller's configuration
  routes; the daemon never does. `bridge.diagnostics` reports the computer and how many requests
  it has routed (#6818, #6820).
- With a computer, the `request` tool's catalog lists the routed packs' verbs as the computer
  serves them, read once when the bridge starts, and `verbs()` reads them again at call time.
  Each read is bounded by the smaller of `call_timeout_s` and the catalog's own limit; a computer
  that does not answer leaves its packs listed as unreadable and the rest of the catalog served
  (#6824).
- `git.pr_state` reads one pull request's state, the check runs and commit statuses at its head,
  and each account's latest decisive review, with no write (#6828).
- `git.fetch` brings one branch, or one pull request's head, from the mapped remote through a
  scratch repository and moves one ref by compare-and-swap; a pull request head lands under
  `refs/fetched/pull/` and stays unpublished (#6832).
- `git.pr_edit` changes a pull request's title or body and `git.pr_close` closes one unmerged.
  Each is bound to `expected_head`, open to the pull request's opener or to a caller the
  `<verb>.others` policy allows, and reports an unknown outcome when the platform's reply does
  not show the change. A title with leading or trailing whitespace or a control character is
  refused, since the platform could store it altered (#6835, #6843).
- `git.commit` takes an optional `merge_parent`, which must be the current tip of a
  remote-tracking ref and not already merged; `expected_head` stays the first parent. khive
  records a merge the caller resolved and computes none (#6825).
- `[exec] cache_roots` names directories every `exec.run` may read, write and load code from, and
  that outlive the run: a compiler's package cache and build output belong there. Nothing under a
  cache root is captured into a run's output tree. A cache root may not hold or sit inside the
  exec root or a read root, each entry is resolved again when a run starts, and an entry that
  resolves through a symbolic link inside the exec root or a cache root is refused. Each receipt
  names the list in `sandbox.cache_roots_digest` (#6807, #6836).
- `[[exec.tool_profiles]]` adds the Metal GPU, exact files and exact listable directories to the
  runs of one registered tool, only on a grant to a named caller, with a rules digest on the
  receipt. A profile's `unix_sockets` key loads, adds nothing and is reported as superseded
  (#6831).
- `exec.run` may bind and connect unix-domain sockets under the run directory and the run's own
  temporary directory; inet, loopback included, stays refused (#6826).
- `exec.tree_put` takes `{path, delete: true, recursive: true}` to remove every entry under a
  directory, matched by path component; a plain delete of a directory refuses and names
  `recursive` (#6841).
- An `exec.run` receipt lists in `env_dropped` the caller's environment keys whose value did not
  reach the run (#6808).
- `comm.quiet(ttl_secs=...)` requests a process-wide quiet window of 1 to 300 seconds for
  background warm and maintenance work. Requests keep the later deadline, so a shorter one cannot
  end another caller's window, and `comm.health.resource.quiet_until` reports the deadline or null.
  Foreground requests, in-flight work, finalization and shutdown continue (#6538).
- `list(kind="memory", exclude_superseded=true)` leaves out memories that have a visible live
  incoming `supersedes` edge, before pagination. A scan stops at 10,000 rows and then reports
  `scan_incomplete: true` with `has_more: true`; continue with the cursor (#6568).
- An `add_edge` changeset in a proposal accepts `metadata`, validated and applied as `link` does
  when the proposal is approved (#6612).
- `khive_vcs` records a snapshot's coverage beside its content hash in the remote cache
  (`SnapshotIdentity`), `read_remote_snapshot_identity` reads it back, and the sync report carries
  the coverage (#6520).
- An audit row written for the anonymous caller carries `client_cwd`, the directory the client
  process reported, with control and format characters removed and cut to 512 bytes. Rows of an
  attributed actor never carry it, and it reaches no gate decision (#6803).

### Changed

- Every `exec.run` gets its own `TMPDIR` beside the run directory, replacing any value the caller
  passes, and removed with the run (#6826).
- `/bin` joins the system read roots of every run, so a shell finds a tool by name, and the `/etc`
  and `/var` links may be inspected so files resolve under the names programs use (#6831).
- The change list in `exec.tree_put`, `exec.tree_diff`, `exec.run`, `exec.receipt` and
  `exec.runs` replies is bounded: at most `changed_limit` changes (default 1000, at most 10,000)
  and 262,144 bytes, one byte bound across a whole `exec.runs` reply. `changed_count` gives the
  full length, `changed_truncated` says whether the list was cut, and `changed_ref` names a blob
  holding the full list as JSON lines (#6841).
- The `writer_attempt` row's `attempt_seq` counts from 1 in each sink directory's file instead of
  per process, and an attempt for a database with no sink route takes no number, so a gap in one
  file's sequence is a row that sink was handed and did not write (#6792).

### Performance

- `git.checkout` of a commit that the same namespace already checked out in the same repository
  answers with the stored tree when every blob of it is still in the store (#6829), and a checkout
  writes only the blobs the store lacks (#6842).

### Fixed

- A store is claimed under ancestor directories the daemon may pass through but not list: the
  ancestors are opened search-only (#6827).
- After authentication, each IMAP command of the email channel has a 15-second budget, and each
  message body fetch 15 seconds plus one second per 512 KiB; a timeout leaves the page's progress
  unchanged for the next poll (#6668).
- A `[git_digest]` remote that carries a user name or password before its host is refused, and
  the refusal names the key without quoting the entry (#6813).
- `ChannelSectionConfig`'s `Debug` prints component names only, since a component's values may
  hold credentials (#6814).
- A `schedule` refusal of an invalid DSL action masks the parser's message, which can quote caller
  text (#6815); wrong-type `schedule.create` and Charter operands are masked the same way in
  their refusals (#6531).
- `khive-text` counts the three ideographic letters of the CJK Symbols and Punctuation block
  (U+3005, U+3006, U+3007) as CJK (#6811).

### Security

- `url` is updated to 2.5.9 and `form_urlencoded` to 1.2.3 for RUSTSEC-2026-0592 (#6809).

### Breaking (configuration)

- `knowledge.import`, `git.digest` and `code.ingest` read only under configured roots, and none
  are configured by default, so each refuses every path until its section names one:
  `[knowledge] import_roots`, `[git_digest] local_roots` and `remotes`, and `[code_ingest] roots`.
  Paths are resolved, symbolic links included, before the check; a `remotes` entry is one full
  `https://host/owner/repo` URL (#6570).
- Config loading now refuses invalid known embedding settings that were previously accepted with
  any value; the daemon does not start with these values: `embed.model` as an empty string or a
  non-string; `embed.dimensions` as zero, a negative value or a non-integer; `embed.device` as
  anything other than `"metal"`, `"cuda"` or `"cpu"`; `embed.auto_embed` as a non-boolean;
  `embed.fields` as a non-table; and `embed.fields.include` as anything other than a non-empty
  array of strings with no blank name, exact duplicate or literal `"kind"`. Valid legacy `model`,
  `dimensions` and `device` values still select no provider, vector size or hardware:
  `[[engines]]` controls providers. A differing model name, dimensions that disagree with the
  default engine's declared dimensions, or any supplied device produces a startup warning;
  agreement is silent. `embed.auto_embed = false` and non-default `embed.fields.include` selectors
  are validated and accepted with a warning. Write-time embedding continues and entity vectors
  use their usual inputs. Unknown `[embed]` and `[embed.fields]` keys still warn and load (#6537).

### Breaking (Rust crates)

- `khive_runtime::RuntimeConfig` gains the public fields `knowledge`, `git_digest` and
  `code_ingest`; `khive_runtime::KhiveConfig` gains the same three and `computer`; and
  `khive_runtime::engine_config::ActorConfig` gains `computer`. A struct literal must set them or
  take them from `Default` (#6570, #6818).
- `khive_runtime::engine_config::ExecSectionConfig` gains the public fields `cache_roots` and
  `tool_profiles`, and `khive_pack_exec::sandbox::Resolved` gains `cache_roots` and
  `tool_profiles`; `khive_pack_exec::sandbox::render_profile` takes the cache roots as a third
  argument (#6807, #6831).
- `khive_runtime::engine_config::EmbedSectionConfig` gains the public fields `auto_embed`, `fields`,
  `model`, `dimensions` and `device`; a struct literal must supply them or end with
  `..Default::default()` (#6537).
- `khive_runtime::DaemonRequestFrame` gains the public field `client_cwd` (#6803).
- `khive_vcs::sync::RemoteSyncReport` gains the public field `coverage` (#6520).

## [0.21.0] - 2026-11-18

### Added

- `KHIVE_WRITER_ATTEMPT_LOG=1` makes the writer sink write one `writer_attempt` row for every
  completed writer-task attempt: the stage intervals, queue depth, labels, `rows_changed`, the
  outcome, a per-process `attempt_seq` and the caller's `request_id`, which the daemon now scopes
  around dispatch (`khive_storage::scope_request_correlation`). Off by default; these rows skip
  the per-row fsync. The sink's `startup` row also carries the linked SQLite version, source id
  and compile options (#6767).
- `comm.read(id=..., mark=false)` fetches one inbound message without marking it read. The
  message's properties, `updated_at` and unread membership are left as stored, and the response
  reports the stored read state. `mark=false` is accepted only with `id`; `mark` defaults to true,
  so existing reads keep marking (#6722).
- New crate `khive-subject`: the ADR-069 subject contract (`OntologySpec`), a Lean declaration
  JSONL scanner (`LeanJsonlScanner`) and a formal extractor (`FormalExtractor`) that turns
  declarations into a typed graph operation plan. It starts no server and writes no
  database (#6744).
- `KhiveRuntime::read_brain_events` exposes the existing namespace-scoped recent brain-event
  reader to embedding hosts (#4554).
- `KhiveRuntime::read_event_counts` and `read_event_page_response` expose the existing event count and
  page readers to embedding hosts with their actor scope, read budgets and response contracts (#4554).
- GQL canonical paths can combine fixed steps and bounded variable segments. The sum of
  variable-segment maxima is capped at ten; traversal depth and weight exclude fixed steps.
  Mixed WHERE expressions run on complete matches, including OR across bindings (#6686).
- GQL supports typed RETURN paths below node properties and edge metadata, explicit DISTINCT,
  and binding counts grouped by the other returned values. Grouping and deduplication precede
  ordering and paging; null zero-hop edges contribute zero to counts (#6687, #6689).
- GQL supports correlated fixed canonical `NOT EXISTS` paths, including intermediate-node
  correlations in mixed paths, with visibility filtering before grouping and paging (#6688).
- Hosts can register caller-owned channels, resident components, `[channel.<name>]` configuration
  validators and `comm.send` routes for custom address kinds before serving, through
  `ServeRegistrations` and `run_with_registrations`. Built-in loops read the same channel registry;
  duplicate and reserved registrations refuse before startup. On Unix, a host carrying validators
  or send routes must be the daemon or set `KHIVE_NO_DAEMON=1`, since a non-daemon host forwards
  its requests to the daemon (#6739).
- With the `native-rerank` feature, `NativeCrossEncoderReranker::rerank_with_hook` and
  `CrossEncoderScorer::score_batch_with_hook` take a borrowed adaptation hook for one call, and
  `NativeRerankResult` reports whether the hook's `apply` ran. Scorers without hook support refuse
  a supplied hook; the existing methods are unchanged (#6741).

### Changed

- `memory.recall` scales the per-entity posterior term toward neutral by the evidence its posterior
  holds: the term is `1 + (t0 - 1) * n / (n + 16)`, where `t0` is the previous multiplier and `n`
  the posterior's observation mass beyond its prior. An entity with little feedback moves a score
  less than before; with no posterior the term is 1, and the [0.85, 1.15] bounds are unchanged.
  The recall score breakdown gains `entity_evidence_mass` beside `entity_posterior_mean` (#6764).
- `memory.recall_candidates` returns the executed collection `plan` beside its existing raw
  arrays; recall ranking, hydration and scoring are unchanged (#6737).
- GQL query-text LIMIT applies after SKIP on each page. Existing terminal-page and sentinel
  rules remain unchanged (#6691).
- Zero-hop query matches retain the same substrate and UUID at both endpoints, zero traversal
  metrics and null final-edge fields, including isolated visible nodes (#6690).
- A `[channel]` key other than `node` is no longer refused at load. Each `[channel.<name>]` table
  is kept and passed to the component registered under that name; a table with no registered
  component, including a misspelt name, is kept with no error (#6739).

### Fixed

- Property strings are checked with their owning credential labels, including inherited labels
  through nested objects and arrays. Context-bound manifest identities prevent a property
  exemption from being reused after its context, path or role changes (#6562).
- Note-key creation, replay admission and direct assignment use the shared secret detector on
  the raw key. Existing keys remain readable, and read/fence selectors retain their shape-only
  validation (#6273).
- A write whose reply is lost after COMMIT reports `write_outcome_unknown` with
  `request_state: side_effects_unknown`; a loss before COMMIT stays `writer_task_terminated`. With
  `write_routing_strict`, a missing or stopped writer owner fails as `writer_owner_unavailable`
  and a write that bypasses the owner fails as `writer_route_violation`, both before any work
  runs (#6740).
- `exec` keeps the child's process group anchored until cleanup: the group is signalled only while
  its leader is unreaped, so a process-group id the system has reused is never signalled (#6718).
- Forwarded event pages keep the caller's original read deadline instead of a fixed 10-second
  transport timeout, so an exhaustive `brain.event_counts` across many pages completes within its
  own budget (#6528).

### Security

- The email channel's SMTP client, `lettre`, is updated to 0.11.24 for RUSTSEC-2026-0560 through
  RUSTSEC-2026-0565: a STARTTLS response injection, missing dot-stuffing after a bare LF or CR,
  quoted local-part misdelivery, a panic on a CR or LF in a display name, a panic on a
  whitespace-only EHLO reply, and unbounded reply buffering (#6768).

### Breaking (Rust crates)

- The exhaustive `khive_storage::StorageError` enum gains `SecretDetected` for credential-shaped
  note keys (#6728). Downstream exhaustive matches must handle
  the new variant. The shared detector and `SecretMatch` live in
  `khive_storage::secret_scan`; existing `khive_runtime::secret_gate` imports remain available.
  Conversion to `RuntimeError` preserves typed secret refusals and the source chain of ordinary
  storage errors.

- `khive_query::GqlQuery` adds `distinct: bool`; direct constructors set it to false for legacy
  behavior. Exhaustive `ReturnItem` matches must handle `Path(String, PropertyRef)` and
  `Count(String)`. Exhaustive `WhereExpr` matches must handle `NotExists(MatchPattern)`;
  `conditions()` and `for_each_condition_mut()` continue to visit only outer scalar conditions.

- `khive_retrieval::execute_hybrid` and `execute_memory_hybrid` take a `PlanProgram` in place of
  the opaque fusion closure, and run the `query_ir` plan it names. The executor now resolves and
  validates the plan before the empty-namespace early return, so a caller with no namespaces
  and an invalid plan gets an error where it used to get an empty outcome (#6737).

- In `khive_retrieval`, the exhaustive `FuseStrategy` enum gains `WeightedRrf`, `VectorOnly`,
  `KeywordOnly` and `Custom`, `QueryNode` gains `Collect`, and `ExecutorError` gains
  `MissingVectorPreparer`, `StrategyValidation`, `RerankResolution`, `Metadata` and `Rerank`.
  Downstream exhaustive matches must handle them. `ExecutorOutcome` gains a public `plan` field,
  the candidate tree the executor consumed, which a struct literal must set (#6737).

- The exhaustive `khive_storage::StorageError` enum gains `WriteOutcomeUnknown` (COMMIT was
  issued and the reply was lost; side effects unknown, not retryable), `WriterOwnerUnavailable`
  (strict routing found no writer owner; not started) and `WriterRouteViolation` (strict routing
  refused a write that bypassed the owner; not started). Downstream exhaustive matches must
  handle all three (#6740).

- The exhaustive `khive_db::SqliteError` enum gains `WriterRouteViolation`.
  `khive_runtime`'s `WireWriterTaskFailure` no longer derives `Copy`, and its `RequestFailed`
  variant gains an `evidence` field. With the `test-support` feature, the
  `khive_db::test_hooks::TestHooks` trait gains the required method
  `test_suppress_commit_reply_after_update` (#6740).

- `khive_runtime::node_config` is renamed `channel_section`; `ChannelSectionConfig` holds opaque
  per-component values (`get`, `iter`) in place of the `node` field, and
  `ConfigError::InvalidNodeConfig` becomes `InvalidChannelConfig` (#6739).

- `khive_runtime::RuntimeConfig` gains the public fields `channel`, `channel_config_validators` and
  `channel_send_routes`; a struct literal must set them or take them from
  `RuntimeConfig::default()`. `khive-mcp` no longer has a `khive-channel` feature: the channel
  crate is always linked, and `channel-email` and `channel-telegram` no longer name it (#6739).

- `khive_pack_memory::config::ScoreBreakdown` gains the public field `entity_evidence_mass`; a
  struct literal must set it (#6764).

## [0.20.0] - 2026-11-16

### Added

- `search` accepts `created_after` and `created_before` for entities and notes: inclusive RFC3339
  instants on `created_at`, combined with the kind, tag and entity-type filters. The bounds apply to
  the ranked candidates each backend returns (limit × 50, at most 500), so a narrow window can
  return fewer results than the limit; this is not an exhaustive time-range scan.
- GQL returns edge metadata and orders results: `RETURN e.id, e.metadata ORDER BY e.metadata.order`.
  Metadata paths work in the existing scalar predicates, and an optional `ORDER BY` precedes
  `SKIP`/`LIMIT`, with the existing deterministic tie order appended.
- `kkernel mcp --catalog-verbosity compact` shortens each verb's line in the request tool
  description to its first-line summary (at most 160 characters), keeping every callable verb, its
  contributor labels and the full-help pointer. `full` stays the default and its text is unchanged.
- Channel health reports the undelivered rows waiting in retry backoff (count, earliest retry,
  oldest creation time, highest attempt count, total backlog), and inbound health reports the time
  since the last successful poll while a channel is in backoff.
- `brain.profile` lists the visible bindings that still resolve to an inactive profile and reports
  `serving_through_visible_binding_while_inactive`.
- Opt-in native cross-encoder reranking of entities through `lattice-inference` 0.15. Scores are
  sigmoid probabilities; the inference dependency stays disabled by default.
- `khive_runtime::attachment_cutover` is now public: `coordinate_attachment_cutover`,
  `coordinate_empty_secondary_attachment_cutover`, `require_secondary_attachment_empty` and
  `legacy_preference_model_count`. An embedding host can bring a V20 database to V21 without
  depending on `khive-mcp`, provided that, when the database holds legacy moodboard preference
  models, it passes a legacy-preference verifier and a blob hydrator; without them the call fails
  closed. `RuntimeError` gains `AttachmentCutoverRequired`.
- `khive_db::migrations::attachment_cutover_would_defer` answers, read-only, whether a store would
  stop at the V21 attachment cutover.
- GQL accepts connected comma-separated `MATCH` paths with one global filter, projection, ordering
  and paging tail. Shared nodes retain all occurrence constraints; matches preserve tuple
  multiplicity. Each edge must be canonical and fixed at one hop.
- `tool.unregister` retires an owned tool registration with its exact namespace-local policies and
  grants in one transaction. Shared pattern rules and other namespaces' pins stay stored, and those
  pins stop matching once the registration is retired. A retired registration is not restored.
- Telegram records each completed poll in channel health, including empty, filtered and held
  pages, and a failed poll keeps the last success time, so `no_success_age_secs` stays available.

### Changed

- `gtd.tasks` returns an object with `tasks` and `has_more: true`, instead of a bare array, when
  more matching tasks remain past the page, so a chain such as `gtd.tasks() | get(id=$prev[0].id)`
  that works on a short queue fails with `substitution_error` once the queue passes the limit: read
  the object's `tasks`, or read the page first and pass the id in a separate call.
- `KhiveRuntime::new` refuses a database below the V21 attachment cutover with the typed
  `RuntimeError::AttachmentCutoverRequired`, whose message names
  `khive_runtime::coordinate_attachment_cutover`, instead of an untyped storage error that pointed
  at `khive-mcp` boot.
- Short-token keyword signals count a one- or two-character word only when it carries a digit (`2`,
  `v2`) or is two uppercase letters (`KV`), so function words such as `a`, `in` and `of` no longer
  change the keyword order of a natural-language query.
- `knowledge.eval_retrieval` reports a query set that does not parse by line and column only, and a
  path it cannot open as `cannot open query set <path>`, so no file content or OS error reaches the
  caller.
- Migration V66 rebuilds the outbox due index without delivered rows, so due-page and backlog reads
  no longer revisit delivered history.
- `tool.register` on an existing name corrects it in place and keeps its identity, source and kind:
  a different source or kind is refused, so register it under a new name. Description and schema
  corrections are accepted, and a schema replaces the whole object. Side-effect and trust
  corrections can only move to a stricter class. The result says whether the row was created,
  updated or unchanged, and an admitted definition change appends one `tool_registration_changed`
  event.
- Tool policy and grant matching folds ASCII case the same way registry identity does, so a policy
  or grant written with another spelling matches the stored tool name.
- Registry construction refuses a public verb whose name belongs to another pack: a bare name only
  from `kg` and only on its allowlist, a dotted name only under the declaring pack's own prefix, and
  `stream.<name>` only from `kg`. No pack may be named `stream`, and a mounted tool source cannot
  register under `stream.`.
- `kkernel` does not load the per-user `.env` file in the khive home directory when an agent actor
  (`agent:` prefix) is named by `KHIVE_ACTOR`, `KHIVE_NAMESPACE`, `--actor` or `--namespace`, or when
  `KHIVE_LOAD_DOTENV` is `0`, `false`, `no` or `off`. An unrecognized value also skips the file. The
  check runs before configuration is read, so an agent named only in a config file needs
  `KHIVE_LOAD_DOTENV=0`.
- SMTP sends try each resolved relay address with a 10-second limit on connect, greeting, EHLO and
  TLS, inside a 120-second limit for the whole transaction. A permanent refusal stops the address
  walk and is reported as permanent.
- Commit ingestion retries a commit whose message the secret gate refuses once, as a replacement
  that keeps only the Git-generated fields (sha, commit date, parents), so the cursor advances past
  it.
- With `KHIVE_EMAIL_TRUST_EXCHANGE_INTERNAL` enabled, email-channel startup states its preconditions:
  the mailbox is hosted by Exchange Online, and its receiving boundary strips sender-supplied
  `X-MS-Exchange-Organization-AuthAs` headers.
- GitHub ingest keeps the first 20 annotation warning details per item with a total count, and
  re-checks the annotation of an item it has already ingested, at most 128 per source per run.
- A failed daemon respawn advises checking the daemon configuration and the installed `kkernel`
  version before retrying.

### Fixed

- `propose` refuses a `supersede_entity` whose operands are not both live entities, naming the
  operand, and apply checks the operands again, so an approved proposal whose operand was deleted or
  merged since is refused instead of applied.
- A search stopped by cancellation returns the typed request-stop error from every phase instead of
  a short page or partial metadata, and its MCP error carries `domain_disposition: "not_committed"`
  and `retryable: true`.
- `comm.send` refusing a non-local self recipient and `memory.remember` refusing its parameters
  report `domain_disposition: "not_committed"`.
- A daemon client refuses an oversized socket path (primary or events) before connecting, recovering
  or spawning a daemon, naming the path, its byte length and the platform limit.
- A channel heartbeat persists again after its `channel_health` note was soft-deleted.
- An events-prune backup receipt authorizes deletion only from the store it copied: the receipt's
  source and the apply target must resolve to the same canonical path.
- `memory.remember` names the parameter or operation to use when it refuses a reserved property.
- `git.digest` reports, in its warnings, an existing issue or pull-request note whose project
  annotation is missing.
- Compact verb catalogs log the same duplicate-contribution warning as full catalogs.
- Brain event-count and event-page refusals mask credentials in an invalid event kind.
- The content secret gate decodes an escaped JSON fragment that follows a stray backslash in prose.
- A server or daemon that never polls external email boots without the comm pack when external email
  is configured; a polling host without comm is still refused.
- KG validation annotations in GitHub format name the NDJSON file that produced each finding.
- A chained `$prev` error after an array result suggests `$prev[0]` and `$prev[0].id`.
- Empty text tables record their FTS rowid-map backfill and sparse schema checks are cached, so
  those reads no longer take the writer on every fetch.
- A search whose required record or metadata read fails returns the error instead of a successful
  page with missing metadata.
- `kkernel mcp --catalog-verbosity compact` is kept when the server is assembled over several
  backends; it came back as `full`.
- Message sender and recipient list filters match stored actor names, so a query by actor finds
  messages sent through comm.
- The secret gate scans an escaped credential at the end of a field whose closing quote is missing,
  and keeps valid escaped spans on either side of a malformed escape.
- A GitHub issue or pull-request number held by more than one note resolves to the same note every
  time (lowest stored id), with one warning.
- A read on a pooled SQLite connection stays cancellable after a progress callback panics; the
  progress handler is reinstalled on unwind.

### Breaking (Rust crates)

- Public structs gained fields, so direct struct literals must set them: `khive_mcp::args::Args`
  adds `catalog_verbosity`, `khive_query::GqlQuery` adds `order_by` (a `Vec` of
  `khive_query::ast::OrderItem`), `khive_rule_evaluator::Violation` adds `source` (an
  `Option<NdjsonSource>`, not serialized), and `khive_pack_git::ingest::IngestReport` adds
  `existing_project_annotation_warning_count` (a `u64`).
- Enum variants gained fields: `khive_db::SqliteError::Migration` keeps the failed migration's cause
  as `source`, and `khive_pack_comm::OutboxScanOutcome::Success` adds `backlog`, so patterns and
  constructors naming every field must include them.
- Enums gained variants, so an exhaustive match must handle them: `khive_query::ast::PropertyRef`
  adds `MetadataPath`, `khive_runtime::RuntimeError` adds `AttachmentCutoverRequired` and
  `SearchRead`, and `khive_types::event::EventKind` and `khive_types::event::EventPayload` add
  `ToolRegistrationChanged`.
- `EventKind::ToolRegistrationChanged` is declared before `LinkCreated`, so every later variant's
  implicit discriminant, from `LinkCreated` through `GrantChange`, rises by one. Code that casts an
  `EventKind` to an integer gets new values; the event names (`EventKind::name` and its `FromStr`)
  are unchanged.
- `khive_db::ProgressConn` is now hidden from the documentation. It stays exported for use inside
  the workspace and is no longer part of the documented API.
- Coordinated search returns its stop error instead of a partial result:
  `khive_mcp::coordinator::CoordinatorService::fan_out_search` and `fan_out_search_scoped` return
  `Result<CoordSearchResult, RuntimeError>`, and `kkernel::coordinator::SubstrateCoordinator`'s
  `fan_out_search`, `fan_out_search_with_visibility`, `fan_out_search_with_token` and
  `fan_out_search_with_token_and_count` return `RuntimeResult<...>`. An implementation of
  `CoordinatorService` must change its signatures to match.
- `khive_query::GqlQuery` adds `additional_patterns: Vec<MatchPattern>`; direct Rust constructors
  must initialize it, using an empty vector for a single path. `patterns()` and `patterns_mut()`
  iterate the required first path and the additional paths in textual order.

## [0.19.0] - 2026-11-11

### Added

- `[actor] require_attributed = true` turns on strict attributed-actor mode, the same as
  `KHIVE_REQUIRE_ATTRIBUTED_ACTOR=1`. Unlike other keys it is ORed across every discovery-tier config
  file, so a project file without it cannot shadow a home config that sets it; an explicit
  `--config`/`KHIVE_CONFIG` file is the only one read. `RuntimeConfig` gains
  `require_attributed_actor` and `ActorConfig` gains `require_attributed`.
- `db_diagnostics` reports `disk_guard.lease_hold_seconds`: how long each volume lease was held, from
  grant to release, as one process-wide histogram per operation class (`writer_task`, `pooled`,
  `standalone`, `bootstrap`, `migration`, `maintenance`). `DiskGuardDiagnostics` gains
  `lease_hold_seconds`.

### Changed

- The workspace moves to rusqlite 0.41.1 (bundled SQLite 3.54.1). Read cancellation is now scoped to
  the connection the read runs on, so a write on another connection of the same thread is never
  interrupted by a read's cancel.

### Fixed

- A warm daemon in strict attributed-actor mode refuses each request frame whose actor is absent,
  empty, whitespace or `local`, before any op in the frame runs, so a batch frame is refused whole.
  Before, only the server and `kkernel exec` checked their own actor.
- The content secret gate scans the decoded value of every escaped string literal inside JSON text, so
  a credential written with one JSON escape is refused. Nested JSON text is decoded up to 8 levels;
  deeper nesting is refused.
- The content secret gate also decodes escaped string runs that appear as JSON fragments inside prose
  or inside a larger value, so an escaped credential in a fragment is refused. A knowledge-graph
  proposal whose changeset carries an escaped credential is now refused when it is proposed.
- A config file that is not the file in use, but is read to look for `[actor] require_attributed`,
  now fails with an error naming that file and the file in use, instead of a bare parse error.

### Breaking (Rust crates)

- Public structs gained fields, so direct struct literals must set them:
  `khive_runtime::RuntimeConfig` adds `require_attributed_actor`,
  `khive_runtime::engine_config::ActorConfig` adds `require_attributed`, and
  `khive_db::diagnostics::DiskGuardDiagnostics` adds `lease_hold_seconds`, whose type
  `khive_db::diagnostics::LeaseHoldDiagnostics` is new.
- `khive_mcp::serve::enforce_strict_actor_mode` takes the configured `require_attributed` value as a
  third argument.
- `khive_runtime::ConfigError` gains the variant `ShadowedTier`, so an exhaustive match on it must
  handle the new arm.

## [0.18.0] - 2026-11-08

### Added

- `kkernel exec --read-only` runs inline DSL against an existing file-backed database through a
  read-only runtime. It runs in process, never forwards to a daemon, and does not prepare or upgrade
  the schema, so a database whose core or pack schema is not already compatible is refused. Every
  operation must be a declared read: a write, an unclassified operation or a side-effecting assertion
  is refused before dispatch. An explicit `--save-file` is still written. The flag is refused with
  in-memory storage, a missing database, declared backends, configured mounts, `--plan`, `--ops-file`,
  `--pending-events`, `--dry-run`, `--serial`, `--atomic` and `--atomic-max-ops`.
- `kkernel memory-edge-namespace-move` reports, and with `--apply` repairs, live edges between two
  memory rows that are stored outside their source row's namespace. The default is a dry run that
  reads a private snapshot and writes nothing. `--db` and `--config` select the database and the
  configuration. It is an offline repair, so stop other writers while it runs. Apply is refused before
  its first edge write when the projected keys collide, moves each edge under a revision guard, leaves
  soft-deleted edges alone, and reports partial progress when it stops early.
- `memory.recall` hits report `hidden_incoming_edges`, `{"total": n, "by_relation": {"supersedes": n}}`,
  the number of incoming `supersedes` edges from memory rows in namespaces the caller cannot read. It
  is 0 when there are none and discloses no id, namespace or content of those rows. Migration 065 adds
  an index on `graph_edges(target_id, relation)` that serves the count.
- `memory.recall` breakdowns add `fused_score`, the fused score before normalization, and `composite`,
  the factors of the multiplicative composite that ranks the hit: `relevance_term`, `temporal_boost`,
  `salience_boost` and `adjustment_factor`. With no reranker weights configured their product is
  `pre_entity_score`. `adjustment_factor` is null when the other three do not multiply to a positive
  number, and `composite` is absent from a hit whose composite arithmetic fell back to a zero score.
  `memory.recall_score` breakdowns add `fused_score` and carry no `composite`.
- `memory.recall` with `include_timings=true` adds `hidden_incoming_us` to its timings, the time spent
  counting hidden incoming `supersedes` edges after ranking. It is null when no ranked hit needed a
  count and a number otherwise, including when the count is zero.
- `brain.unbind` replies add `removed_by_namespace`, an object mapping the namespace of each removed
  binding to its count, which is empty when nothing matched. `removed` and `unbound` are unchanged.
  With no `namespace` argument the call matches bindings of every namespace, subject to its other
  filters.
- `git.digest` replies report issue and pull request notes that lack their project annotation:
  `missing_project_annotation_count` (null when the census is unavailable),
  `missing_project_annotation_note_ids` (at most 20 ids), `project_annotation_census_complete` and
  `project_annotation_notes_scanned`. Each ingest pass counts notes whose `project_id` names the
  repository anchor but that have no live `annotates` edge to it, including notes older than the remote
  ingest floor or already acknowledged by a checkpoint. It classifies at most 1000 notes, the ones with
  the lowest ids, and changes no edge or cursor. A failed census adds a warning to the reply and does
  not fail the pass.
- `khive_storage::SqlReader::query_consume` and the `khive_storage::SqlRowConsumer` trait consume a
  read-only statement one row at a time into caller-owned state without collecting the rows. The
  provided method returns an unsupported error and never falls back to `query_all`; the SQLite readers
  implement it and keep their transaction and cancellation handling. The memory and knowledge ANN
  corpus loads decode their rows through it.
- `khive_storage::GraphStore::count_hidden_incoming_memory_edges` counts live incoming edges between
  live memory rows, by target and relation, that sit outside a given set of visible namespaces, and
  returns no source id or namespace. The provided method returns an unsupported error and the SQLite
  store implements it. `khive_db::backend::StorageBackend::list_edge_namespaces` lists the distinct
  namespaces that hold edges.
- `khive_mcp::serve::resolve_runtime_config_with_actor_ownership` and
  `khive_mcp::serve::ConfiguredActorOwnership` resolve a configuration and defer the
  `[actor] owned_namespaces` decision. The configuration it returns has no owned namespaces until
  `ConfiguredActorOwnership::finalize` keeps them, which it does only when the final actor is the actor
  whose configuration declared them.

### Changed

- An edge between two memory rows now lives in the namespace of its source row. `link` and an
  `apply_changeset` link operation refuse to write such an edge under any other namespace, before
  anything is written, and a bulk `link` that mixes namespaces fails before its first write. Restoring
  a soft-deleted memory-to-memory edge is refused when the stored edge's namespace differs from its
  source row's, with advice to leave the tombstone deleted and create a replacement link in the source
  namespace. A restore whose preconditions change before it commits now returns an invalid-input error
  that asks for a retry, where it returned an internal error. A refusal names the source row's
  namespace as the one to use only when the request can read that namespace, and otherwise says that
  the source row is in a namespace the caller cannot read. Edges with a non-memory endpoint are
  unchanged. `kkernel memory-edge-namespace-move` repairs edges already stored elsewhere.
- `neighbors` anchored on a memory row always returns an object with `neighbors`, `next_after` and
  `hidden_incoming_edges`. Without `limit` it used to return a bare array of hits, and `next_after`
  is now null in that case. `hidden_incoming_edges` is `{"total": n, "by_relation": {...}}`, the
  count of incoming memory edges stored in namespaces the caller cannot read, with no id, namespace
  or content. It is 0 for direction `outgoing`. `by_relation` lists each relation of the filter, or
  with no filter each relation above zero. Other anchors keep their reply shapes.
- `memory.remember` now also reserves the `properties` key `supersedes`, which `memory.apply_batch`
  writes. The refusal points to `link(relation="supersedes")`. `memory.apply_batch` still writes the
  key on the rows it creates and refuses a batch row that supplies it, with `reserved-property`.
  Stored rows keep the property.
- `memory.apply_batch` refuses, before any lookup or write and in a dry run as well as a real run, a
  batch name whose row keys the content gate would refuse. The error names the batch name as the
  cause and gives the detector, and it does not show the derived key. Only the key shapes that valid
  writing rows of the call would use are checked, so create-only batches keep their key format.
- A cold-miss `memory.recall` on a writable store now runs its detached ANN build as admitted warm
  work, so shutdown can wait for it, cancel it or report it like other admitted work. The build used
  to run outside warm admission. Warm admission is one permit pool for the runtime
  (`[runtime] warm_concurrency`, default 1), so a cold recall for one embedding model can queue behind
  another embedding model's build and, past `ann_ready_timeout_ms`, return the degraded reply while
  its own build stays queued. A build that is cancelled, refused or times out in finalization also
  returns the degraded reply, each with its own reason.
- `brain.profiles`, `brain.profile` and `brain.bindings` replies include `namespace`, the namespace
  the call ran in. `brain.bind` of an unknown profile now names that namespace in its not-found error
  and says that a profile created with `namespace=X` is bound with `namespace=X`. Binding matching is
  unchanged: with no `namespace`, `brain.bind` stores the binding with `*`, `brain.resolve` matches
  only bindings stored with `*`, and `brain.bindings` and `brain.unbind` apply no namespace filter.
- A full `knowledge.index` pass (no `ids`) selects atom ids first and reloads each batch's payloads by
  id just before embedding. An atom edited after selection is indexed from its updated payload, an atom
  deleted after selection counts as skipped, and an atom created after selection waits for the next
  run. Progress counts processed ids, including batches in which every selected atom is gone.

### Performance

- A full `knowledge.index` pass reads the atom catalogue by seeking past the last row of the previous
  page instead of using `OFFSET`, so reading a page no longer walks and discards the rows before it.
  It also keeps only atom ids while selecting, so it no longer holds the whole catalogue's text across
  embedding calls.

### Fixed

- A full `knowledge.index` pass no longer skips live atoms when atoms earlier in the catalogue order
  are deleted while it runs. An atom that stays live with unchanged ordering keys is visited once; one
  that is created, deleted, restored or moved to another namespace during the pass may or may not be
  visited.
- A reminder created with an explicit `namespace` is delivered to its creator's default `comm.inbox`.
  It fired and its receipt read `succeeded`, but the message was stored in the reminder's namespace,
  which a default `comm.inbox` call does not read. The delivery now goes out as the verified creator on
  the default path, and a gate policy sees it as a default-path `comm.send` in `local`. Scheduled
  actions other than reminders still run in the event's namespace, and the claim and outcome receipt
  stay in the event's namespace.
- `memory.recall` hides a row that a `supersedes` edge names when the edge sits in any namespace the
  caller can read. The lookup used to read only the request's primary namespace, so a default recall
  returned the old row after `memory.apply_batch` wrote the edge in the caller's own namespace. A
  recall with an explicit `namespace` reads where it did before.
- A `supersedes` property now hides a recall candidate only when it is a full UUID or an id prefix of
  at least 8 lowercase hexadecimal or hyphen characters. It used to match any prefix, so an empty or
  one-character value hid an unrelated candidate.
- `memory.recall` with `include_breakdown=true` reports the relevance a hit was ranked with. The value
  was normalized a second time, so a hit under the default reciprocal-rank fusion read 1.0 where its
  ranked relevance was lower. Ranking and scores are unchanged, and `weighted.*_contribution` is now
  computed from the ranked relevance.
- `memory.apply_batch` refuses a row whose key is held by a memory with a different stored
  `batch_row`, with `dedupe-name-taken`, when that holder appears after the up-front check. It used to
  report such a replay as deduped and assert its `supersedes` edge. The row now reports `refused` and
  no edge is written.
- `memory.apply_batch` refuses a later `supersede` row that carries the same typed payload as an
  earlier row with a different `part`, with `duplicate-payload` naming the earlier row's index and
  part. One call could store the same successor twice. A row that replays an existing stored key wins
  over a new row wherever it sits, and rows whose typed payloads differ in any field stay separate
  writes.
- A task written with a `due` deadline refuses a `properties.timezone` that is not an IANA zone name
  or null, even when a valid zone was chosen elsewhere, as with a `stream.append` task record. The
  stored task keeps the canonical `due_timezone` and no longer keeps the raw `timezone` property.
- `[actor] owned_namespaces` follows one rule in `kkernel exec` and the MCP entry point: the list is
  kept only when the final actor, after any `--actor` pin, is the actor whose configuration declared
  it. `kkernel exec --actor` naming the declaring actor after a project configuration selected a
  different actor used to drop the list and now keeps it. Any other final actor, including an
  anonymous caller, gets none of it.
- The events server cancels an in-flight `QueryEvents` or `QueryEventPage` read when its client
  disconnects, as it already did for count reads. The read used to run to completion while it held a
  reader and an admission slot.
- Dropping a `khive_db::maintenance::DeclarationWriter` releases its claim even while a duplicate or
  inherited descriptor of the claim file stays open, so a new claim on the same root no longer reports
  `Busy` after the writer is gone. A process that only reuses the process id does not release a claim
  it did not take.

### Breaking (Rust crates)

- Public structs gained fields, so direct struct literals must set them:
  `khive_pack_memory::config::ScoreBreakdown` adds `fused_score` and `composite`, whose type
  `khive_pack_memory::config::CompositeFactors` is new; `khive_pack_git::ingest::IngestReport` adds
  `missing_project_annotation_count`, `missing_project_annotation_note_ids`,
  `project_annotation_census_complete` and `project_annotation_notes_scanned`; and
  `kkernel::exec::ExecArgs` adds `read_only`.

## [0.17.0] - 2026-11-04

### Added

- `kkernel db import-notes` restores exported note rows (JSONL, one note per line) into an existing
  database with their original ids, namespaces and timestamps. A row whose id is already present is left
  unchanged and counted; `--verify` reads every row back and fails when any differs. A row carrying a
  runtime-owned property key is refused before any row of its file is written. Restored keyed memories
  carry no write-epoch marker, so an exact replay of one's key returns the unavailable receipt error with
  reason `receipt_epoch_unknown`; recall is unchanged.
- `kkernel reindex --fts-only` rebuilds entity and note FTS documents without any embedding model, so no
  vector is dropped or written and the knowledge pass is skipped.
- `memory.apply_batch` rewrites a chunk of memories in one checked call. A call carries a batch
  name and 1 to 200 rows. A `supersede` row writes a new memory with a `supersedes` edge to the
  old row and leaves the old row unchanged. A `create` row writes a new memory. A `skip` row
  writes nothing, and a `delete-candidate` row writes nothing and is listed in the reply. Every
  row is checked before anything is written, and a refused row does not stop the others. The
  call is a dry run unless `dry_run` is `false`. Each written row stores the batch name and an
  idempotency key derived from the batch, the old id and `part`, so re-running a chunk writes
  only what is missing. An anonymous caller is refused.
- `memory.remember` takes an optional `properties` object, stored beside `memory_type` and
  `tags`. It holds at most 32 keys. Each key is 1 to 64 characters: a lowercase ASCII letter,
  then lowercase letters, digits or `_`. Each value is a string, a finite number, a boolean or
  an array of strings. The serialized object may be at most 8192 bytes, and a larger object is
  refused, not truncated. The keys `memory_type`, `tags` and `attribution` are reserved.
- `memory.recall` hits report `namespace`, `tags` (`[]` when none) and `properties` (`{}` when
  none). Existing hit fields keep their names and meanings.
- `memory.recall` breakdowns add `weights_served`, `namespace`, `pre_entity_score`,
  `entity_term`, `local_factor` and `duplicate_penalty`.
- `[actor] owned_namespaces` in `khive.toml` lists namespaces the actor owns, such as the
  namespaces its helper processes write into. Each entry must be a valid namespace other than
  `local` and the actor's own `id`, and entries must be unique. A non-empty list requires an
  explicit `id`. An invalid list is refused when the configuration loads. `memory.apply_batch`
  accepts an old row in an owned namespace. Ownership grants no write access and widens no read.
- `brain.create_profile` takes an optional `local_factor`, a finite number from 0.5 to 1. Any
  other value is refused. `brain.profile` reports the factor beside `posterior_means`. Recall
  scales hits from the shared `local` namespace by a served profile's factor. A profile without
  one applies no factor.
- `moodboard.search` takes an optional `rerank` argument in the opt-in moodboard pack.
  `"visual"`, the default, is the exact image-embedding cosine ranking, and its reply is
  unchanged. `"fused"` also ranks assets by how well their captions match the query asset's
  name and caption, then combines both rankings with weighted reciprocal-rank fusion.
  `descriptor_weight` (default 0.5, strictly between 0 and 1) sets the caption share of the
  score. `rrf_k` (default 60, from 1 to 10000) sets the fusion constant. Both are refused unless
  `rerank` is `"fused"`, and an unknown `rerank` value is refused. A fused reply adds a `rerank`
  block. Each hit reports its visual and caption rank and score, each null when the asset is
  absent from that ranking. A query asset with no caption returns the visual ranking.

### Changed

- `memory.remember` without a `namespace` argument writes semantic memories to the caller's
  actor namespace, as episodic memories already did. Semantic memories used to go to `local`.
  A caller with no configured actor still writes to `local`. An explicit `namespace` still
  wins, and rows already in `local` stay where they are. A
  deployment that reads shared facts through `local` must list the writing actors in
  `visible_namespaces` or pass `namespace="local"`. `memory.prune` still defaults to `local`.
- A `memory.remember` write from a caller with no configured actor stores
  `attribution: "unresolved"` in its properties, with or without a `namespace` argument. The
  reply then includes `"attribution": "unresolved"`.
- `memory.recall` with a served brain profile ranks hits with the configured default weights.
  The weights the profile's posterior means project to are reported per hit as
  `profile_component` in the breakdown and no longer change the ranking.
- Per-entity brain posteriors move only on explicit feedback sent through `memory.feedback`. A
  recall hit still moves the entity-blind relevance and temporal posteriors, but no per-entity
  posterior. A note read moves no per-entity posterior. On restart, replay routes each stored
  event to the profile that served it, as the live path does.

### Fixed

- `comm.thread` answers a root message or `after` cursor outside the caller's mailbox view the
  same way it answers an unknown id. The not-found error no longer names the requested id, and
  a hidden cursor gets the invalid-input error an unknown cursor gets. Visible replies still
  resolve to their thread.
- Tool policy and grant timestamps stored as fractional or out-of-range numbers are no longer
  truncated or silently treated as absent. A numeric timestamp is accepted only when it converts
  to an integer without loss. A malformed row that the check consults is reported as an internal
  error that names the row and the column.
- The secret gate no longer refuses a note that cites a line with a backtick-quoted reference
  such as `:1324`, followed by a later `path:line` citation near a trigger word. Assignments next
  to a quoted reference are still refused.
- A client whose configuration has no `[visibility_receipts]` section now matches any daemon
  with a current receipt policy, so its requests reach the daemon instead of falling back to
  local dispatch. A client that declares a receipt ring still needs the daemon's ring.

### Security

- The supervisor's marker ownership lock is opened through the checked opener the daemon locks
  use. A symlink at the lock path is refused without touching its target. An existing lock file
  loses its group and other permission bits, and a new one is created with mode 0600.

### Breaking (Rust crates)

- Public structs gained fields, so direct struct literals must set them:
  `khive_runtime::RuntimeConfig`, `khive_runtime::RequestIdentity`,
  `khive_runtime::DaemonRequestFrame` and `khive_runtime::engine_config::ActorConfig` add
  `owned_namespaces`; `khive_brain_core::ProfileRecord` adds `local_factor`;
  `khive_pack_memory::config::ScoreBreakdown` adds `weights_served`, `namespace`,
  `pre_entity_score`, `entity_term`, `local_factor` and `duplicate_penalty`; and
  `kkernel::reindex::ReindexArgs` adds `fts_only`.

## [0.16.0] - 2026-11-01

### Added

- `gtd.counts`, a read-only count of one assignee's live tasks by status that loads no task
  bodies. `by_status` has an entry for every task status, zeros included; `open` sums the
  non-terminal statuses and `total` sums all of them. With `tag`, the reply adds the
  assignee's open tasks carrying exactly that tag: at most `limit` rows (default 50, 1 to
  200) of `id`, `title`, `status`, `priority` and `updated_at`, ordered by priority and then
  oldest update, with `truncated` true when more are open. The gtd pack now has eight
  verbs, 161 in total.
- `khive_storage::note::NoteTimeOrder::UpdatedAt` (`updated_at ASC, id ASC`).
- `KHIVE_EMAIL_TRUST_EXCHANGE_INTERNAL` (default `false`): for a mailbox hosted by Exchange
  Online, a message from a maintainer on the mailbox's own domain that arrives with a single
  Exchange same-tenant `AuthAs: Internal` stamp and no authentication-results header is
  attributed to that maintainer instead of reading as `auth-absent`. Every other message keeps its
  existing result. Use it only for Exchange Online mailboxes: the rule relies on Exchange removing
  organization authentication headers from mail arriving from outside the tenant and stamping its
  own. Before enabling it, confirm on the mailbox that outside mail carrying a forged
  `AuthAs: Internal` arrives with a different stamp or with a second copy of the field. Other mail
  hosts may keep sender-supplied headers and must leave it off (ADR-056, Amendment 2026-11-01).
- A routing seam for node addresses in `comm.send`. An embedder installs a
  `khive_pack_comm::node_route::NodeSendRoute` with `CommPack::with_node_route`; a recipient
  written as a node address (`khive1:`, scheme matched case-insensitively) is then sealed by
  that route and stored as a sender transport row, and two racing sends with the same
  idempotency key replay the first result. `khive_runtime` keeps the history of confirmed
  node public keys (`retain_confirmed_node_pins`, `NodePinKey`, `NodePinRecord`) in a new
  `comm_node_confirmed_pin` table (migration 064); a retained key is never overwritten or
  deleted. This release installs no route.
- The configuration file accepts a `[channel]` section whose only key is a `[channel.node]`
  table. The table is held as given and is not read; any other key under `[channel]` is
  rejected.

### Changed

- `comm.send` to a node address (`khive1:`) is refused before anything is written when no
  node route is installed, which is the default. Such a recipient never falls through to a
  local mailbox, and a node address with surrounding whitespace is refused, never trimmed.

### Performance

- Consolidating a memory-mapped vector index no longer copies the whole mapped corpus into
  owned memory first. Inserting into a mapped index still does.

### Fixed

- A keyed `memory.remember` that matches a stored memory returns the stored note even when
  the replay names a source record that was never created or has since been deleted. A new
  key still refuses a missing source and writes nothing.
- Entity `search` drops a candidate that is deleted or hidden between candidate retrieval
  and the metadata fetch, instead of returning it with null metadata. A page can therefore
  hold fewer hits than `limit`.
- When an MCP session starts a daemon, the bridge now passes the session's `--config` and
  `--db` overrides to it, so the started daemon opens the store the session named.
- Stale daemon cleanup keeps a reachable or ambiguous socket when the PID file is missing,
  invalid or unreadable, and removes a socket or PID file only after confirming it is the
  same file it inspected.
- The exec pack's run-directory capture skips an entry whose name is not valid UTF-8 and
  reports it by its escaped bytes and parent path, instead of replacing the name lossily.

### Removed

- The unpublished `khive-channel-node` crate. The hosted service builds the node client;
  this repository keeps the routing seam described under Added.

### Security

- Daemon lock files that are written to are opened relative to a validated parent
  directory. Unsafe paths, such as a symlinked lock, an unsafe ancestor directory or a
  directory another user owns, are refused, and owned lock files have their permissions
  tightened through the opened file. An owned default lock directory is repaired to mode 0700.

### Breaking (Rust crates)

- `khive_runtime::KhiveConfig` adds `channel`, the `[channel]` section. Direct struct literals
  must set it or use `Default`.
- `khive_channel_email::EmailChannelConfig` adds `trust_exchange_internal`. Direct struct
  literals must set it.
- New enum variants: `khive_runtime::ConfigError::InvalidNodeConfig` and
  `khive_storage::note::NoteTimeOrder::UpdatedAt`. Neither enum is `#[non_exhaustive]`, so
  downstream exhaustive matches must handle them.

## [0.15.0] - 2026-10-31

### Added

- `embedding_truncation_report` replies may now include `discarded_tokens` and
  `token_reporting_unavailable` counters. Both new counters are omitted when zero.
  Document embeddings report provider token cuts alongside the existing byte limit,
  and truncation refusals include provider-token counts when available.
- `khive_runtime::KhiveRuntime::prepare_link_metadata` applies the shared
  dependency-kind defaults to caller-resolved entity kinds without I/O.
- Writer contention diagnostics now report per-pool FIFO admission depth, its
  high-water mark, capacity rejections and bounded lifetime duration histograms.
  Snapshots identify the FIFO stage and report unavailable call/rotation metrics
  explicitly. Reading them never starts a writer or changes admission routing.
- `db_diagnostics` reports a process-wide `code_map_vfs` block: `quarantine_occupancy`,
  `quarantine_cap`, `registrations` and `registration_cap`, each read under its ledger's
  lock without retiring entries. The block is observe-only and has no stability contract.
- Add the CLI operator `kg.proposal_cleanup(older_than="30d")` to archive old
  applied and rejected proposals in the selected namespace. The duration uses
  positive whole seconds, minutes, hours or days, and retention follows the last
  projection activity. Ordinary lists hide archived proposals; proposal identity,
  lookups, parent references and lifecycle event history remain available.
  The operator follows normal write policy and is unavailable through MCP or
  multi-operation atomic requests. Migration V58 follows V57 from #5185.
- `khive_query::compile_with_mailbox` compiles a GQL or SPARQL query with a caller-derived
  `QueryMailboxScope`, filtering every note source, synthetic observation target and graph
  edge in the compiled SQL by the note store's mailbox rule. `khive_query::compile` keeps
  its unscoped behavior for callers that supply no scope.
- Add `stream.truncate` to remove a stream prefix atomically while preserving its sequence
  floor. `stream.read` and `stream.stat` report the floor, and empty streams retain their
  sequence position.
- KG archive imports now support explicit conflict handling, a dry-run preflight and forced
  skipping of invalid edges. Dry runs report the planned counts without writing; force only
  relaxes endpoint validation.
- Change sets add `RestoreOp` for active entities, notes and edges, and soft-delete inversion
  now produces restore operations. Restore cannot yet be applied, and schema-version 1
  change sets no longer decode.
- `attach(id, role, bytes, media_type?)` stores a role-keyed attachment on an existing entity or
  note on the main backend, replacing any earlier attachment in that role. Representations a pack
  protects stay with that pack, and inline input keeps the 64 MiB limit. `get` returns role-keyed
  attachment metadata and hydrates only the roles a caller requests, with verified base64 bytes;
  an unknown role is refused. Soft deletion keeps attachment rows and hard deletion removes them.
- `RuntimeCloseOwner` closes a quiescent single-backend runtime slot explicitly. A successful close
  waits for the audit tasks, drains the writer and joins the final store's timeout sink. Progress
  survives cancellation, and while other holders keep pool, backend or audit roots alive the close
  reports `Incomplete` with the observed strong counts so the host can release them and retry.
  Runtimes with embeddings, ANN, blob hydration, split events, host background loops or several
  backends are refused at preflight. Ordinary `Drop` remains best effort.
- Add `charter.*` verbs to compile and publish workflow definitions, start and advance
  runs from recorded or sampled observations, inspect status, and cancel open runs.
  Definitions use registered vocabularies; `request_id` makes writes safe to retry.
  Phase revisits include new evidence, and only declared triggers advance generation.
- New crate `khive-capability`: sealed process-local grants, authenticated durable grant
  envelopes and attenuating capability delegation. With its `authority-store` feature,
  authority records, typed change history and replay receipts are stored in `khive-db`
  transactions, and bootstrap state is written atomically.
- `khive-db` records edge-governance decisions and invalidations in a new dormant
  schema. The tables preserve decision history and native edge changes, without
  activating governance checks or changing ordinary edge writes.
- Failed dispatch audit events carry a typed `error_class`. `brain.event_counts`
  groups recognized classes and counts missing, malformed or unknown classes as
  unclassified, without changing caller errors or retry behavior.
- Audit success retention supports `reduced` and `all` through
  `KHIVE_AUDIT_SUCCESS_ROWS`. Reduced mode omits or samples successful rows for
  selected trusted handlers; `db_diagnostics` reports the decisions and
  `brain.event_counts` includes stored sampling metadata.
- Add `kkernel db events-prune` to preview and remove eligible polling-dispatch audit
  events. Applying a plan requires a verified backup and digest, uses bounded batches,
  and can resume after interruption.
- Add `kkernel kg export --ndjson` to write sorted `entities.ndjson` and `edges.ndjson`
  files for a project.
- `kkernel kg init` creates a versioned `.khive/kg/schema.yaml` when it is absent and
  publishes its default files atomically; it can also offer to install a pre-commit hook.
- Add `NoteStore::assign_note_key_if_unset` to assign a key once to an existing live
  note that does not have one.
- Add explicit workspace mirroring with `WorkspaceMirrorConfig` for polling intervals
  and include/exclude path globs. Each mirror pass atomically commits its document,
  index and edge changes, and cursor.
- Background warm-up and maintenance work can be bounded with
  `runtime.warm_concurrency` and `runtime.maintenance_concurrency`.
- Register the document subtypes `note`, `summary`, `handoff`, `transcript` and `other`
  as accepted values.
- `db_diagnostics` reports note-search routes for each opened backend.
- Add `grant_is_active_on` to `khive-pack-tool::policy` to check whether a held grant
  is active at a supplied time.

### Changed

- khive builds on lattice 0.15.0 (`lattice-embed`, `lattice-inference` and `lattice-fann`).
  `kkernel` keeps the BERT vocab-size and tokenizer truncation warnings out of its log at the
  default level, as before; truncation is still reported per write through
  `embedding_truncation_report`. Moodboard descriptors now report inference version 0.15.0, so
  their fingerprints and model keys change and existing moodboard vectors need reindexing;
  preference bundles trained under 0.12.0 fail closed on load and need retraining. The
  moodboard pack also pins every lattice crate those three resolve to at `=0.15.0`, so a fresh
  resolution cannot pick a newer patch release of a transitive lattice crate under an unchanged
  descriptor fingerprint.
- **Breaking:** `exec.events` returns every event `id` as a string: a UUID for new
  lifecycle events and a decimal string for legacy rows. New lifecycle events use
  the shared event store with the caller's canonical actor attribution. Legacy
  rows remain visible in the same oldest-first list, ordered by timestamp and
  string ID before applying the requested limit.
- The knowledge suggest verb now admits unspaced Chinese, Japanese and Korean queries by counting
  every two supported letters as one word, while retaining the existing whitespace-piece
  count for other scripts.
- Successful search audit records include the retrieval arms actually started, lexical match
  mode, effective limit and result count, including for empty results.
- `kkernel reindex` reads `[embed].batch_size` from the selected config file when the option
  is omitted; `--batch-size` takes precedence and the configured value is bounded to 1 to 500.
- Quarantined email records now retain the parsed To recipients in `quarantine_claimed_to`.
  Empty recipient lists and malformed-message envelopes omit the field.
- `comm.thread` renders only the selected visible message owners when building message JSON
  and previews, avoiding rendering discarded rows.
- Atom weights are applied to knowledge search results after embedding blending and status
  normalization. Missing weights use 1.0, and unavailable weight reads preserve results with
  a degradation reason.
- Event-count cursor reads now preserve typed `Timeout` and `AdmissionTimeout` refusals from
  storage, including failures while checking page-boundary completeness.
- When `KHIVE_SEARCH_PROFILE` is enabled, deadline phase records now carry the same search
  call and backend identifiers as their profile records, distinguishing timeout and late
  completion observations.
- Legacy quarantine cleanup now has a partial index for its typed quarantine and blank-slug
  filters, while keeping the existing expiry-or-creation ordering.
- MCP instructions now direct clients to the `request` tool's verb list for linked packs
  that are not loaded.
- MCP server instructions no longer repeat the verb catalog already present in the `request`
  tool description.
- Entity vector searches exclude knowledge atom vectors before candidate limits are applied,
  so nearby atoms cannot crowd entities out of entity search results. Other vector searches
  retain their existing populations.
- SQLite vector batch searches now use one admitted reader and one read transaction per batch,
  so every query sees the same snapshot. Per-query failures remain isolated.
- Writable cached SQL queries on standalone writers and pools with the write queue disabled
  now take write admission immediately before execution and retain the connection through
  settlement. Queued writer queries retain their existing read-only behavior.
- Standalone database writes now use consuming write owners that keep the connection and
  volume lease through settlement, including when an async observer is cancelled.
- Malformed active tool-grant rows now return an authorization error naming the row and
  invalid column, instead of falling through to policy or the default decision.
- Windows code-map pools can now obtain the native handle for an opened main database file,
  allowing the post-open identity check to succeed without reopening the path.
- Event-daemon supervision retains a child handle after transient exit-poll errors, allowing
  a later poll to reap it and preventing a second daemon from starting beside it.
- On Unix, dropping a volume lease explicitly unlocks its file before closing it, so a
  duplicated descriptor cannot keep the old lease locked.
- Refusal diagnostics now mask credential-shaped values before including them in error messages:
  brain profile lifecycle and feedback signals; comm inbox box and status values and thread order;
  scheduled-action `kind`, `entity_kind` and `note_kind`; session export formats, resume and export
  ids, list timestamps and search sources and timestamps; memory types, fusion strategies and
  feedback signals; knowledge feedback signals and section keys; knowledge import `chunk_strategy`
  and `format`; and tool argument values. Ordinary invalid values, accepted-value lists, validation
  order and error variants are unchanged.
- Invalid KG search `text_mode`, `source` and `order_by` values are now named in the diagnostic,
  masked when credential-shaped, and an invalid tool string-list argument identifies the refused
  element.
- `kkernel reindex` warns once when the selected configuration sets `embed.batch_size` above the
  500 cap, naming the file, the configured value and the effective value. An explicit
  `--batch-size`, an in-range value, a validation-only run and single-record repair do not warn.
- Bounded FTS ranking (`RankWithinCap`) materializes the bounded candidate rows before ranking,
  avoiding a second id lookup, and duplicate ids outside the exact filters no longer expand the
  gather cap. Default ranked search is unchanged.
- The default `kkernel` and `khive-mcp` builds no longer link the agent, telemetry and web
  packs; enable `pack-agent`, `pack-telemetry` and `pack-web` to include them.
- S3 blob storage is linked only when the `blob-s3` feature is enabled. A build
  without that feature refuses S3 configuration during load.
- `kkernel kg import` reads native khive archives without extra features. Enable
  `kg-adapters` for JSON, NDJSON, CSV, TSV or BibTeX imports; unsupported formats
  are refused before the source is read.
- Published `kkernel` binaries strip symbol tables; panic file and line information
  remains, while backtrace frame names are omitted.
- Refusal diagnostics mask credential-shaped caller values across `gtd`, `blob`,
  `memory`, `runtime`, `git`, `comm`, `schedule`, `brain`, `kg` and `knowledge`.
  Invalid values still receive the existing validation result without echoing a
  credential-shaped value.
- `knowledge.suggest` and `knowledge.compose` now share the same query admission
  counting rules.
- `khive-fs::read_link_at_bounded` returns complete symlink target bytes within a
  caller-supplied cap, or an explicit too-large result. `khive-pack-exec` uses this
  shared bounded read when capturing symlink targets.
- Ordinary KG note lists and searches now default to active notes. Set `note_status` to
  `archived` or `any` to include other live statuses.
- Integer request parameters accept exact whole-number JSON floats; fractional or
  inexact values remain refused.
- `brain.feedback` and `memory.feedback` accept canonical `id` parameters and retain
  `target_id` as a legacy alias.
- Outbound mail tagged `traffic:list` can use a separate footer selected by
  `KHIVE_EMAIL_LIST_FOOTER_FILE`; list mail is refused if the configured footer cannot
  be read.
- Edge property updates now shallow-merge patches, preserving omitted values and
  treating `null` as a value.
- `comm.health` reports current resident memory as `rss_bytes` separately from the
  lifetime peak `max_rss_bytes`.
- Entity updates persist unfinished indexing targets and report indexing status with
  post-commit degradation details.
- Audit events for `comm.inbox`, `comm.cleanup_expired_quarantine`, `whoami`,
  `comm.probe`, `comm.cursor_get` and `comm.heartbeat` now include a `retention` object
  with the class, policy and seven-day horizon.
- `traverse` advertises `ids` as its canonical root parameter while retaining the
  legacy input.

### Performance

- `khive-fold`: the diversity selector keeps one indexed queue per category (#5856).
  `selector/diversity_scale` grows 7.1x from 1,000 to 5,000 candidates (scaling exponent
  1.22, previously 2.07), with output identical to the previous selection loop.
- `khive-db`: edge inserts and updates are faster (#5962). Against the same tree with the
  change reverted, `edge_mutation/bulk_insert_100` takes 0.20x the time, `bulk_insert_1000`
  0.28x, `update_weight_metadata` 0.43x and `update_endpoint` 0.44x, and the dormant
  edge-governance triggers no longer add a measurable cost to inserts and updates (#5922).
  Interleaved A/B, 8 rounds per arm, x86-64 Linux.

### Fixed

- `neighbors` now declares its `include_entity_type` parameter, so `verbs()` and `help` list
  it. The handler already accepted it; only the declaration was missing.
- `query` now applies the caller's mailbox view inside the compiled SQL, before matching,
  ordering and pagination, as `get`, `search`, `list`, `neighbors` and `context` already
  did, so another actor's message copies and quarantine records can no longer be read
  through a query. An edge whose endpoint is a hidden message is dropped.
- Idle ANN checkpoint tasks now release their runtime and storage handles when the final
  ANN owner is dropped, without waiting for the checkpoint interval.
- Updates rustls-webpki and webpki-roots to patched releases addressing RUSTSEC-2026-0381
  and RUSTSEC-2026-0382.
- Knowledge search recovers eligible rows from the namespace index before checking FTS
  membership when the bounded global FTS window contains foreign or ineligible rows.
- `brain.resolve` now returns a successful absence result when a loaded consumer has no
  eligible profile, without adding an error audit row.
- Ordinary runtime builds no longer retain per-generation audit history that is only read by
  instrumentation; cumulative counters and health metrics remain available.
- Non-Unix builds no longer compile Unix-only event forwarder and server exports.
- `RankWithinCap` text search keeps every exact filter when a candidate id occurs in more than one
  namespace.
- `kg.restore` refuses tool registry records, preserving the registry's retired
  entries from restoration through the KG update path.
- Coordinated `link` requests validate the ordinary link parameters after admission
  and before the coordinated write. Invalid weights, resurrection types and unknown
  arguments receive the same refusal as a direct link request.
- Vamana medoid selection now averages the sampled rows, so ordered inputs do not
  bias the graph's starting point toward early rows.
- Event lookup by identifier now searches across namespaces while preserving the
  caller's visibility rules.
- Entity `create` refuses the note-only `content` field and directs callers to use
  `description`; note content remains accepted.
- Cached single-statement writes reject transaction-control SQL before choosing a
  writer route. Use `atomic_unit` for statements that must run in one transaction.
- Updates `ctutils` to 0.4.4 to address RUSTSEC-2026-0385.
- Updates `tokio` to 1.53.3 to address RUSTSEC-2026-0386.
- Startup validates pack declarations and reports all missing dependencies for selected
  packs in one error.
- `kkernel kg init` skips existing scaffold leaves without following links.
- Resuming `kkernel db events-prune` keeps every previously batched ID in the authorized
  digest, including rows skipped or still present after an interrupted batch.
- `kg validate --fix` pairs results by source path and rule ID, and reports results after
  fixes are applied.
- Generic edge-rule violations now identify the edge record that failed validation.
- MCP stdio remains open for requests received before initialization.
- Workspace mirroring reads the current document head and superseding edges from one
  statement.
- `exec` shutdown settles admitted recall-ledger work before closing audit writers and
  shares the bounded storage-settle deadline across recall and writer tasks.
- Git document suffix matching now requires a path boundary, and exact document URI
  matches rank ahead of basename fallbacks.
- `khive-wire-protocol` enforces positive request deadlines and object event payloads;
  clients follow the required handshake sequence and reject errors with invalid scopes.
- `neighbors` advertises the canonical `id` parameter and retains `node_id` as an alias;
  `verbs()` and `help` list the supported inputs.
- Knowledge operations preserve indexed refusal details and known atomic settlement
  outcomes in their responses.
- Text search now prefers eligible matches for one- and two-character query tokens
  without narrowing the query.
- Credential trigger words in ordinary path references no longer cause unrelated values
  to be refused.

### Removed

- `khive_storage::graph::CommitAnnotationCursorValue`,
  `khive_storage::graph::CommitAnnotationGuard`, and
  `khive_storage::graph::CommitAnnotationInsertOutcome`.
- `khive_storage::GraphStore::insert_commit_annotation_if_absent` and
  `khive_runtime::KhiveRuntime::link_commit_annotation_if_absent`.
  Git reconciliation uses pack-owned predicates and the existing generic
  create-only graph insertion instead.
- `khive_db::stores::graph::GraphMutationRequest::CommitAnnotation` and
  `khive_db::stores::graph::GraphMutationOutcome::CommitAnnotation`.
- The npm distribution is no longer built or published. Use [khive cloud](https://khive.ai)
  or build `kkernel` from source.

### Security

- Memory writes refuse keys that contain credential-shaped values.
- Refusal diagnostics now mask credential-shaped values in `exec` string-type errors.
- GitHub ingestion settles secret-refused records with safe replacements so processing
  can continue without retaining the refused values.
- Code-map opens are refused when a map path reaches its eight-handle quarantine limit.

### Breaking (Rust crates)

- `khive_retrieval` re-exports `EmbedError`, `EmbeddingModel`, `EmbeddingService`,
  `CachedEmbeddingService`, `NativeEmbeddingService` and `EmbedResult` from lattice-embed, so they
  now carry lattice 0.15's definitions. `EmbedError` no longer has the `AttestationReportSize` and
  `ResourceBudgetOverflow` variants.
- `khive_runtime::DocumentEmbeddingOutcome` adds `provider_token_count`; direct
  struct literals must set it. `EmbeddingTruncationReport` adds `discarded_tokens`
  and `token_reporting_unavailable`; literals must set them or use `Default`.
- `khive_db::diagnostics::WriterContentionDiagnostics` adds `writer_admission`,
  `writer_admission_unavailable_reason`, `audit_success_rows_omitted`,
  `audit_success_rows_sampled_out` and `audit_success_rows_forced`.
  `khive_db::diagnostics::RuntimeAuditBatchMetrics` adds `audit_success_rows_omitted`,
  `audit_success_rows_sampled_out` and `audit_success_rows_forced`. Direct struct literals must set them.
- `khive_db::diagnostics::DbDiagnostics` adds `code_map_vfs` and `note_search_routes`. Direct struct literals
  must set them.
- `khive_db::WriterGuard` no longer hands out its connection: `conn`, `conn_mut` and the
  `Deref`/`DerefMut` impls to `rusqlite::Connection` are removed, and `transaction` now
  takes the guard by value. Write through the consuming `WriterGuard::autocommit` or
  `WriterGuard::transaction`, which admit the write before it runs and settle the
  connection before the guard is released.
- `khive_db::ConnectionPool::open_standalone_writer` is removed. Use the consuming
  `standalone_autocommit` or `standalone_transaction` operations, or the restricted
  `open_standalone_checkpoint` handle.
- `khive_changeset::Op` adds `Restore`, and `khive_changeset::InvertError` adds
  `InverseRestore`, which also moves the implicit discriminant of `InverseUpdate`.
  Exhaustive matches on either enum must handle the new variant.
- `khive_runtime::KhiveConfig` adds `embed`, the `[embed]` table that carries the
  reindex batch size. Direct struct literals must set it or use `Default`.
- `khive_runtime::RuntimeError` adds `CanonicalUnsupportedOperation` and `BatchWrite`. Exhaustive
  matches must handle them.
- `khive_runtime::RuntimeConfig` and `khive_runtime::engine_config::RuntimeSectionConfig` add
  `warm_concurrency` and `maintenance_concurrency`; direct struct literals must set them or use `Default`.
- `khive_runtime::PackLoadError` adds `MissingDependencies`; exhaustive matches must
  handle it.
- `khive_runtime::ConfigError` adds `BlobS3FeatureDisabled`, returned when S3 blob
  storage is configured in a build without `blob-s3`, and `InvalidRuntimeConfig`. Exhaustive matches must
  handle them.
- `kkernel::kg::ImportArgs` adds `on_conflict`, `force`, `dry_run` and
  `continue_on_error`, and `kkernel::kg::ExportArgs` adds `ndjson`. Direct struct literals must set them.
- `khive_types::EventKind` adds `GrantChange`; downstream exhaustive matches must handle it.
- `khive_runtime::ProcessResourceUsage` replaces `rss_bytes` with `max_rss_bytes`, the lifetime peak.
  Direct struct literals must use the new field; for the current resident size call
  `khive_runtime::resource::current_rss_bytes()`.
- `khive_runtime::secret_gate::RedactionSurface` adds `WorkspaceMirror`, which moves the implicit
  discriminants of `McpDiagnostic` and `GateProbe`. Exhaustive matches must handle the new variant, and code
  that relies on the cast values must be updated.
- `khive_runtime::config_ledger::record_config_locked` is removed; use `KhiveRuntime::record_config_locked`,
  which takes the value as a closure.
- `KhiveRuntime::link_commit_annotation_if_absent` is removed, and `khive_storage::graph` removes
  `CommitAnnotationCursorValue`, `CommitAnnotationGuard`, `CommitAnnotationInsertOutcome` and
  `GraphStore::insert_commit_annotation_if_absent`. Historical commit-annotation repair goes through
  `khive_pack_git::reconcile::run_reconciliation`.
- `khive_storage::NoteFilter` adds `note_status`; direct struct literals must set it or use `Default`.
- `khive_pack_git::ingest::IngestWriteRefusal` adds `redacted`. Direct struct literals must set it.
- `khive_pack_charter::CharterPack` is now a struct that owns its runtime instead of a unit struct, and it no
  longer implements `UnwindSafe` or `RefUnwindSafe`. Construct it with `CharterPack::new(runtime)`.
- `khive_pack_charter::transition::RunState` adds `Terminated`, which moves the implicit discriminants of
  `Cancelled`, `Superseded`, `Invalidated` and `Failed`. Exhaustive matches and code that relies on the cast
  values must be updated.
- `kkernel` and `khive-mcp` no longer enable `pack-agent`, `pack-telemetry` or `pack-web`
  by default, nor the optional pack dependencies behind them. Crates that depend on
  `kkernel` or `khive-mcp` and use those packs must enable the features.

### Upgrade note

- Change sets now use schema version 2. Change sets stored at schema version 1 no longer decode,
  so a canonical proposal stored before this release must be proposed again.
- `cargo install kkernel` now builds without the agent, telemetry and web packs, S3 blob
  storage and the JSON, CSV and BibTeX KG import formats. To keep them, install with
  `--features pack-agent,pack-telemetry,pack-web,blob-s3,kg-adapters`.
- This release adds database migrations V58 to V63: the proposal archive, the legacy
  quarantine index, the stream truncation floor, the edge-governance tables and the
  authority store, and pending entity indexes.
- Qwen3Embedding4B log lines that lattice 0.12 kept out of the `kkernel` log now appear at warn:
  - `Metal forward failed (seq_len=...), falling back to CPU`, when the Metal forward pass fails
    and the model runs on CPU instead (target `lattice_model_qwen3_embedding`).
  - `failed to parse inference_config.json, using defaults`, when the model directory's
    `inference_config.json` does not parse (target `lattice_model_qwen3_embedding`).
  - `persistent Qwen cache not restored: model or tokenizer revision is unknown`, new in lattice
    0.15, once at model load when the model directory records no model or tokenizer revision
    (target `lattice_embed`).
- khive does not save lattice's persistent Qwen embedding cache, so the cache file-name change
  in lattice 0.15 needs no action.
- Moodboard: assets indexed under lattice 0.12 are not found until they are indexed again, and
  a preference bundle trained under 0.12 is refused at load with "moodboard preference model has
  the wrong FANN identity" until it is trained again.

### Known issues

- Edge deletes and product merges still carry the dormant edge-governance trigger cost,
  about 13 to 15 percent on `edge_mutation/delete_hard` and `delete_soft` and 11 to 12
  percent on the 8-edge product merges (#6118).

## [0.14.0] - 2026-10-18

### Added

- `NoteStore::try_patch_note_properties` applies guarded partial property writes,
  forward-only expiry and a monotonic update timestamp in one storage operation.
  Its provided default returns `Unsupported`; existing implementations remain
  source-compatible. Comm duplicate-quarantine repair now uses this typed operation
  through a channel-ingest capability, preserving its property guards and writer
  admission while removing the pack's repair SQL.
- `KHIVE_EMAIL_EXTERNAL_INBOUND=enabled` receives authenticated mail from outside senders
  (delivered as untrusted external messages and routed as with external senders configured)
  without setting `KHIVE_EMAIL_EXTERNAL_SENDERS`, so outbound external sending stays disabled.
  Start-up fails while it is enabled and `KHIVE_EMAIL_EXTERNAL_INBOUND_ACTOR` is unset or
  empty, and on any other non-empty value.
- With `KHIVE_EMAIL_SUPPRESSION_MIRROR_URL`, `KHIVE_EMAIL_SUPPRESSION_MIRROR_TOKEN` and
  `KHIVE_EMAIL_SUPPRESSION_MIRROR_MAX_AGE_SECS` set, the email outbox reads the complete set of
  remote one-click suppressions and records every missing key in the local suppression list
  before an external message is sent (ADR-200 section 6, Amendment 4). A failed read keeps
  external messages pending, and external admission refuses with `suppression mirror stale`
  once the last successful read is older than the maximum age. Each outbox cycle also reads
  the mirror when its stamp is half the maximum age old, so an idle deployment stays fresh.
- Configured embedding engines may name custom pack providers. MCP, ingest and downstream
  host composition register providers before binding ordered peers and their declared
  dimensions, without loading models. Missing providers fail startup; explicit no-embedding
  runtimes keep no configured default while explicit manual named access remains available.
- `khive-lion-core` copies Apache-2.0 `lion-core` 0.4.0 and adds `Kernel::with_key`
  for caller-supplied seal keys. All-zero keys are refused; initialization starts
  at epoch zero with no previous key and the same empty, deny-all state.
- Add `schema()` for loaded vocabulary and attributed endpoint declarations, including
  entity subtypes, counts and a stable content hash. The proposed ADR-084 contract
  remains pending acceptance and conformance validation.
- `apply_changeset` applies a complete canonical NDJSON change-set as one bounded, ordered
  writer transaction. Staged create and link identifiers survive application, updates
  compare the captured values of the fields they touch, and deletes compare the whole
  captured record except `updated_at`. `kkernel kg apply` submits the delta through the
  daemon, and reviewed canonical proposals use the same path. Merge is refused.
- When a coordinated kg search hits its deadline, the `backend search task timed out` and
  `backend search task completed after the shared request deadline` warnings add
  `in_flight_phase`, `phase_elapsed_ms`, `active_phases` and `completed_phases`, naming
  what the backend search was doing. `khive-storage` gains
  `request_context::SearchPhaseTrace`. Deadlines, budgets, retries, ordering and results
  are unchanged.
- `comm.health` reports an outbox scan health snapshot for the email and Telegram
  transports: completion and success times of the pending-row query and observations of
  the bounded eligible page. A failed scan keeps the previous success time.
- Explicit KG imports honor `[schema].strict`, which defaults to true. Strict mode refuses
  an unknown entity kind before the destination is set up; relaxed mode keeps its spelling
  and warns once per distinct kind. Local VCS sync degrades unknown kinds to `concept` and
  records `khive:degraded_kind`.
- `code_map_root` and `[[code_maps]]` entries (`name`, `path`, `source_root`) in
  `config.toml` are validated entry by entry and loaded once into a runtime registry of
  code maps (ADR-139). A malformed entry is rejected by name without stopping the
  configuration from loading.
- `code.list`, `code.search` and `code.deps` read operator-registered code maps: list and
  search paginate deterministically with a cursor bound to the map registration and
  filters, search ranks exact, then prefix, then interior name matches, and dependency
  traversal returns nodes breadth-first with incoming normal, dev and build dependencies,
  accurate node-limit truncation and every dependency edge among the returned nodes. The
  three verbs are classified as reads.
- `link` responses disclose a `dependency_kind` the server inferred, with a hint for each
  inferred value; a caller-supplied `dependency_kind` suppresses it. Bulk hints keep the
  caller's input indices across skips and failures, and an atomic link response carries
  the hint captured while the plan was prepared.
- The code pack's source ingest records the literal source-file inputs a module names:
  `include!`, `include_str!` and `include_bytes!` arguments, `#[path]` attributes,
  `#[doc = include_str!(...)]`, and filesystem read calls whose argument is a string
  literal.
- Guarded create-only edge insertion: `khive-storage` adds `GraphStatementGuard`,
  `GraphStatementGuardFailure` and `EdgeInsertIfAbsentOutcome`; `khive-db` evaluates each
  read-only guard statement inside the edge's writer transaction; `khive-runtime` adds
  `link_if_absent_with_guards`.
- `khive_types::app` declares a khive app as plain data (ADR-203): name, version, signer,
  the verb inventory with a rights class per handler, and the kinds it contributes.
  `AppManifest::validate` and `AppManifest::admit` refuse incomplete or conflicting
  manifests, naming the conflicting owner.

### Changed

- `RetrievalPersistence::new` now accepts `Arc<dyn SqlAccess>`. Snapshot writes and
  namespace clears use the backend writer route; loads and statistics use its
  reader. Core migrations install the snapshot table and namespace index. The
  existing `init_schema` compatibility bootstrap now uses the admitted writer.
- `khive-retrieval` weight updates and batch reads now accept `&dyn SqlAccess`
  instead of a raw SQLite connection. Pass the migrated backend's SQL access handle;
  updates and audit rows commit together through its writer route, and read-only
  handles refuse updates. Storage failures use `PersistError::Storage`.
  Core migrations now install `atom_weights` and `weight_events`; the standalone
  `init_weight_schema` bootstrap remains available for compatibility.
- Edge-weight validators use the shared `khive-types` predicate,
  preserving numeric boundaries and validation diagnostics.
- With a configured runtime actor, a message the email channel quarantines, whatever its
  reason, is addressed to that actor (the maintainer) instead of the routed landing actor, so
  the mailbox recipient check keeps the quarantine record and its content reference out of
  every other actor's inbox, thread, read, get and search results. This applies to records
  ingested after the upgrade: a quarantine record already stored keeps the landing actor it
  was written with, and nothing re-addresses it. A runtime with no configured actor keeps the
  landing actor.
- The email opt-out label (ADR-200 Amendment 2) now reads the first non-quoted paragraph of a
  reply rather than its first line, so a phrase a mail client wrapped onto the second line still
  counts, and the phrase list gains the plain asks for no more email ("don't email me",
  "do not contact me", "no more emails" and their spellings). The bare words "email me" are not a
  phrase: a reply asking us to email the docs is delivered without the label.
- Email quarantine distinguishes `auth-untrusted`, a message whose authentication results
  headers were present but not trusted, from `auth-absent`. The record carries the anchor
  mode, the header family and the identifier as an escaped string of at most 128 bytes.
- Bulk `link` responses report `inferred_count` instead of repeating an inference
  explanation for every edge; `verbose=true` keeps the indexed hints and per-edge
  explanations. Singleton `create` edge results disclose inferred dependency kinds.
- `context` charges anchor-to-anchor edges against the response budget and returns an
  anchor edge only when both of its anchors were admitted (ADR-140 Amendment 1).
- A best-effort mark-read failure carries `mark_error_details` (typed code and stage, and
  the native SQLite write stage and result codes where present) beside `mark_error`.
- On Linux with glibc, the runtime returns the transient heap of a native embedding
  model load to the operating system once the built-in embedder has loaded.

### Fixed

- SQLite volume-lock refusals name the directory or lock file that could not be used and the
  underlying I/O error, and name both ways to choose another directory: `KHIVE_VOLUME_LOCK_DIR`
  for the default directory resolver, or the caller-supplied lock directory setting. Headless and containerized deployments require a writable home
  directory or an absolute, writable lock directory shared by all cooperating khive processes
  of the deployment; an unusable directory still refuses the open rather than falling back to
  a database-specific directory.
- An authenticated opt-out in a message that screening quarantines as `screened` now records
  the reply-stop suppression for its sender before the quarantine is acknowledged, as a
  delivered opt-out already did. No other quarantine reason records an opt-out, and ingest
  refuses one claimed on them.
- A registered code map whose main database file has more than one link is refused at
  registration and on every read, and the guarded read-only file system checks the link
  count on the file SQLite reads before any row is read (ADR-139 Amendment 2). A
  wrong-typed `code_maps` or `code_map_root` value fails the configuration load with the
  key named. `khive_db::file_identity::file_link_count` reads the link count from an open
  file.
- `db_diagnostics` collects `size_composition` only when the read snapshot holds at most
  8,192 pages and 32 MiB, checking both in the same snapshot; a larger store gets no
  composition and `size_composition_error` names the observed footprint and the limits.
  The limits bound the work admitted, not elapsed time. `size_composition=false` still
  skips the walk.
- The write-path secret gate treats `head=<40-hex>`, `head <40-hex>` and the equals form
  of the other revision markers (`sha=`, `commit=`, `revision=`, `rev=`) as revision
  labels instead of refusing them as credential tokens.
- The web pack's disk ingestion encodes each file name as a URL path segment, so `#`, `?`,
  `%` and `\` in a name no longer turn into a fragment or query and collapse two files onto
  one document.
- `khive-pack-brain` builds without the `lattice-router` feature no longer fail clippy
  with unused imports.

### Breaking (Rust crates)

- `khive_runtime::KhiveConfig` adds `schema`, `code_map_root` and `code_maps`, and
  `khive_runtime::RuntimeConfig` adds `code_map_root`, `code_maps` and
  `code_map_protected_database_paths`. Direct struct literals must set them.
- `khive_pack_code::CodeSourceIngestReport` adds `source_reads`,
  `khive_types::ProposalAppliedPayload` adds `preimage`, and `kkernel::kg::ImportArgs` adds
  `config`. Direct struct literals must set them.
- New enum variants: `khive_runtime::AtomicOpFailure::{OwnerSnapshotConflict,
  PreimageMismatch}`, `khive_runtime::AtomicOpPlan::Canonical`,
  `khive_runtime::RuntimeError::CanonicalAdmission`, `khive_runtime::ConfigError::SchemaParse`,
  `khive_types::ProposalChangeset::Canonical` and `kkernel::kg::KgCommand::Apply`. None of
  these enums is `#[non_exhaustive]`, so downstream exhaustive matches must handle them.
  `ProposalChangeset::Canonical` precedes `Compound`, whose implicit discriminant moves from
  6 to 7.
- `khive_runtime::AtomicOpPlan` is no longer `UnwindSafe` or `RefUnwindSafe`.
- `khive_pack_brain::persist::PersistenceTracker` no longer has the public
  `increment_dirty` and `reset_dirty` methods.

## [0.13.0] - 2026-10-15

### Documentation

- Accept ADR-200, the external email policy: sender scope, suppression, unsubscribe and
  screened inbound delivery.
- Accept ADR-106 Amendment H, a per-event missed-schedule policy in which `catch_up_once`
  requires an explicit `max_lateness`.
- Accept ADR-140, the context graph payload budget rule; ADR-089 now points to it.
- Accept the ADR-102 and ADR-046 2026-10-14 amendments: a staged change-set lands through one
  atomic `apply_changeset` verb, and canonical change-set proposals land through the same path.
  Neither is implemented yet.

### Added

- `knowledge.lint` inspects the caller-visible graph against the thirteen built-in hygiene
  rules and returns typed violations, with statistics taken before any fix. Requested fixes
  soft-delete unchanged dangling edges, propose questions about duplicate groups and mark
  unchanged superseded entities deprecated, each checked inside its own transaction; the
  receipt keeps earlier committed fixes when a later one conflicts or fails. The gate
  classifies the verb as Write. Custom rules (`knowledge.lint_config`) remain deferred.

- With `KHIVE_EMAIL_EXTERNAL_SENDERS` set, authenticated mail from outside senders passes
  deterministic screening and routes to a verified thread owner, a configured recipient alias
  or a fallback actor. Delivered messages read back marked `origin: external` and
  `trust: untrusted` with the rule IDs that matched. A screening rule can withhold the body:
  the message is delivered with a rule-ID placeholder, and its `quarantine-original` attachment
  owns the original MIME bytes, which the recipient actor or the configured maintainer reads
  through `comm.withheld_body`. A reply asking to stop records an address suppression
  before the message is acknowledged. With the variable unset, startup and mail handling are
  unchanged.

- `schedule.remind` and `schedule.schedule` accept `misfire_policy` (`skip` or
  `catch_up_once`) and `max_lateness` (positive seconds, required with `catch_up_once`). An
  overdue `catch_up_once` event dispatches its latest due occurrence once when that occurrence
  is no older than `max_lateness`; older occurrences are recorded as missed and never
  dispatched. Events without a policy keep the existing skip behaviour and the
  `KHIVE_FIRE_GRACE_SECS` window.

- `kkernel kg review` reads Tier 1 eligibility from the same rules snapshot it validates
  with. An optional `[tier]` section configures the operation kinds, link relations, mutable
  entity fields and minimum link weight eligible for Tier 1. Empty lists narrow eligibility,
  and judgment relations, destructive operations, existing-edge updates, low weights and
  error findings still require Tier 2. `khive-rule-evaluator` now depends on
  `khive-changeset`.

- `comm.withheld_body` reads the original RFC 5322 bytes of a delivered withheld external
  message, base64-encoded with their size. Only the message's recipient actor and the
  configured maintainer may read it; any other caller is refused before the original is read,
  and an id that is not a delivered withheld message is refused. Every call writes an audit
  event naming the caller, the message id and the outcome. The response never carries a
  content reference.

- `EntityPosteriors::fold_evidence` applies weighted `supports` and `refutes` evidence
  to a claim's posterior, rejecting invalid relations and weights before changing values
  or eviction order. Either signed zero is a mutation-free no-op.

- Inbound email follows one disposition order. A malformed or oversized message is quarantined
  first. A subject of the form `unsubscribe <token>` whose token verifies records an outbound
  `recipient_key` suppression entry (source `mailto_token`) and the message is neither delivered
  nor quarantined. With external senders configured, an inbound suppression entry matching the
  authenticated sender address or its exact domain quarantines the message with reason `blocked`.

- `KHIVE_EMAIL_AUTHSERV_ID` accepts `!topmost:<authserv-id>` (`TrustAnchor::TopmostWithAuthservId`).
  Only the topmost `Authentication-Results` header is considered, as with `!topmost-no-authserv-id`,
  and it is trusted when it carries the configured `authserv-id` or none. This covers Exchange
  Online, which stamps `mx.microsoft.com 1` on its own header for some senders and no `authserv-id`
  for others. An empty or malformed id after the prefix fails configuration. Adding the variant to
  the public `TrustAnchor` enum is a breaking change for exhaustive matches.

- With `KHIVE_SEARCH_PROFILE` set, each search the coordinator runs across configured backends
  writes one JSON line per stage to stderr (`backend`, `merge`, `fanout`, `finalize`, `hydrate`
  and `search`), grouped by a call id that a nested search shares with its outer call. A
  `backend` line names the backend, its hit count and its outcome (`ok`, `error` or `timeout`).
  With the variable unset nothing is written and no stage timer reads the clock.

### Changed

- With no configured floor, the filesystem blob store's free-space floor is 2% of the volume
  holding the blob root, never less than 5 GiB, instead of a fixed 100 GB. A configured
  `floor_bytes` is used as given, including `0`. `FsBlobStore::DEFAULT_FLOOR_BYTES` remains,
  deprecated.
- Event counts keep the caller's request-read budget (`KHIVE_REQUEST_READ_TIMEOUT_SECS`)
  instead of the fixed 10-second RPC timeout, and typed read and admission timeouts cross the
  events wire intact. The events protocol version is now 6, so clients and daemons must be
  upgraded together.
- Configurable graph rules share the pure `khive-rule-evaluator` crate between
  `kg validate` and `kg commit`, using captured NDJSON inputs and explicit citation
  time. Runtime and offline checks share the canonical endpoint table and matcher.
- Name the distinct query admission policies `khive_text::is_meaningful_text_query`
  and `khive_pack_memory::scoring::is_meaningful_recall_query`, preserving their
  existing behavior. Both `is_meaningful_query` functions remain as deprecated
  compatibility wrappers for one release; callers should use the replacement names.

### Fixed

- A daemon that supervises an events daemon now holds each request until that child's socket
  answers for the first time, instead of dispatching while the child is still starting. A write
  sent in that window could commit its domain change and then report a failed audit commit. If the
  socket has not answered within 10 seconds of startup, requests are refused before dispatch with
  `events_daemon_unavailable`, `retryable: true` and `domain_disposition: not_committed`, naming
  the socket, until it answers. Probe frames are answered without waiting.

- The email poll loop no longer holds its IMAP page without bound. Every cause that holds a page,
  a `comm.ingest` refusal or a quarantined message's original that cannot be stored, now counts
  toward one bound per message: the message is recorded as quarantined on its 60th failed poll
  while the store refuses it as retryable, and on its 5th for every other cause. If the original
  cannot be stored, or the record that references it is refused, the record is written without it
  and names the reason. `comm.health` reports `consecutive_held_polls`, `held_messages`,
  `last_held_at` and `last_quarantined_after_hold_at` per channel.

- External inbound email no longer routes on an unproven thread UUID. A sender-asserted
  `X-Khive-Thread-ID` that names a thread routes only when that thread holds an outbound email
  whose Message-ID verifies under the configured mailbox domains, the same proof the
  `In-Reply-To`/`References` Message-ID path already requires. A UUID naming any other thread
  falls through to the recipient aliases and then the external inbound actor. Maintainer mail
  keeps its existing resolution.

- A new quarantine record's `comm.ingest` receipt now reports whether the record kept its original:
  `quarantine_original_retained` (a boolean) and, when it is false,
  `quarantine_original_not_retained_reason` naming the stored reason. A non-quarantine message and a
  deduplicated acknowledgement carry neither. The success heartbeat gains `originals_not_retained`
  (a running total of records written without their original, with `original_not_retained_reason`),
  `original_retention_state` (`retained` or `failing`), `notices_failed` (a running total) and
  `notice_config_error` (cleared by a later success that omits it); a failure heartbeat refuses all
  of them. `comm.health` reports each per channel, `null` for a writer that does not report them and
  for quarantine-only entries.

- Brain verbs report storage timeouts and admission refusals as typed storage errors instead
  of internal errors, so callers keep the retryable classification.

- A note update whose model reindex fails after the commit returns the typed committed
  degradation error, naming each failed model and stage, instead of reporting success.

- A verified mailto opt-out received while the email host has no comm store is kept for retry
  instead of being consumed as already recorded.

- With `KHIVE_RECALL_PROFILE=1`, each memory recall labels its stage records with its own call
  ID and writes exactly one `total` record on every exit, including empty results, errors and
  cancellation.

- Events store directory refusals name the database path and the ownership, permission or
  location remedy.

### Performance

- Reindex writes each page of notes or entities to the full-text index as one batch, keeping
  successful documents when one in the page is refused.
- Vamana insertion reuses pooled visited-node scratch instead of allocating it per insert.

### Breaking (Rust crates)

- `khive_channel::ChannelEnvelope` adds `inbound_delivery`, the host-verified routing for an
  inbound message (never serialized). Direct struct literals must set it, usually to `None`.
- `khive_runtime::events_split::EventsRequest::CountEvents` and `CountEventsGrouped` add
  `operator_read_budget_secs`, and `EventsResponse::Error` adds `read_failure`. Direct
  constructors and exhaustive destructurings of these variants must account for them.
- `khive_runtime::RuntimeError` adds the `LintFix` variant, which keeps a lint fix's typed
  cause and its confirmed receipts. The enum is not `#[non_exhaustive]`, so downstream
  exhaustive matches must handle it.
- `khive_channel_email::config::TrustAnchor` adds the `TopmostWithAuthservId` variant for
  `!topmost:<authserv-id>`. The enum is not `#[non_exhaustive]`, so downstream exhaustive
  matches must handle it.

## [0.12.0] - 2026-10-13

### Documentation

- Accept the ADR-048 graph lint contract for #4813: thirteen built-in rules, typed
  reports and statistics, and guarded fix receipts. The verb remains unimplemented.
- Accept the `kg.proposal_cleanup` operator contract: hide old applied or rejected
  proposals using an archive marker while retaining their identity and event history.
  Retention follows last projection activity. The handler remains unimplemented.
- Accept ADR-037 configuration-bound namespace and project-root rules for remote
  cached-entity reads, preserving origin and refusing remote mutations. The read
  remains unimplemented.
- Accept ADR-035 embedding pipeline configuration, legacy-key compatibility and
  import strictness rules, with an ADR-001 companion distinguishing explicit import
  from VCS snapshot degradation; edge relations remain closed. The configuration
  remains unimplemented.

### Added

- Weighted memory reranking recognizes a precomputed `graph_proximity` feature.
  `RerankFeatures` gains the public field and a zero-valued `Default`; direct struct
  constructors must supply it. Recall handlers supply zero pending graph gathering,
  default weights remain empty, and rerank provenance records the recognized feature.
- `khive-brain-core` exposes evidence-only posteriors with explicit event/read clocks,
  checked half-lives, decay-before-add and a fixed read-time prior. Regressed writes
  preserve the entry; invalid or overflowing updates refuse atomically. Existing
  posterior storage, folds and serving paths remain unchanged.
- Packs can declare note property policies and discover the validated registry boot snapshot.
  Comm declares its nine existing kind-specific protected properties; writer enforcement is unchanged.
- `db_diagnostics` accepts `backend=<name>` to inspect only the opened database serving that
  backend, and `size_composition=false` to skip the `dbstat` walk, which reads every page of
  each file. Every file-backed report now carries `page_accounting` (`page_size_bytes`,
  `page_count`, `freelist_pages`), three pragma reads that are reported either way.
- `memory.recall` accepts `include_timings=true`, which returns this call's retrieval stage
  wall times (`embed_us`, `fts_us`, `ann_us`, `fresh_tail_us`, `hydrate_us`, `null` for a
  stage that did not run), `total_us`, `retrieval_rounds`, and per-round `candidate_limit`,
  `text_hits`, `vector_hits`, `hydrated` and `eligible` counts. An array response becomes
  `{results, timings}`; an object response gains `timings`. No environment variable or
  restart is needed; `KHIVE_RECALL_PROFILE` keeps working as before.

- `khive-retrieval` adds pure query-variant normalization and bounded RRF-60 admission
  merging. Original-query fallback preserves its bytes, generated variants are validated
  as a whole, and admitted IDs retain variant and retrieval-source attribution.
- `kkernel kg update <remote> [--ref <ref>]` resolves a Git ref to a full commit SHA
  and atomically updates that remote in an existing schema.yaml, reporting both old
  and new commits while preserving archive-content pins and other YAML values.
  Rust clients with exhaustive `KgCommand` matches must handle the new `Update` variant.
- Runtime packs may expose an optional `ContextContributor` capability with owned request
  and slice types and explicit score semantics. Registry discovery preserves pack order;
  context composition and execution remain separate.
- `EmbeddingCosineReranker` scores every supplied entity candidate in a named engine,
  preserves missing vectors with their incoming scores and an explicit flag, and implements
  the retrieval `Reranker` trait without a namespace-wide candidate cut.
- `khive-graph-diff` compares in-memory entity, edge and note NDJSON states with
  deterministic additions, removals and field changes, preserving missing versus null.
- Add explicit event sink declarations in `khive-types`. All existing event kinds
  retain `caller_event_store`; the closed metadata API requires each new kind to
  declare its sink. Event routing and storage behavior are unchanged.
- A standalone session raw-value codec writes level-3 zstd frames with BLOB
  prefix `0x01`, borrows legacy TEXT unchanged, and refuses unknown formats or
  malformed data. Callers select the decoded BLOB size bound; mirror storage
  paths and dictionaries remain unchanged.
- `VectorStore::scan_vectors` enumerates persisted vectors in UUID-ordered pages
  with exact metadata filters and an explicit row limit. SQLite reads stored bytes
  through reader admission; pages do not form a cross-request snapshot.
- The opt-in `charter` pack installs the seven recording tables from ADR-193 and
  provides revision-and-state checked transaction helpers. This schema foundation
  exposes no verbs, grants no action admission, and does not enforce merges.
- `khive_runtime::hooks::refuse_shared_create` provides a kind-owned creation refusal hook.
  Memory and channel-health hooks share its `InvalidInput` diagnostic, naming the specialized
  writer while retaining their update and proposal guards.
- `KhiveRuntime::resolve_prefix_in` resolves UUID prefixes in a named pack-owned table,
  reporting distinct-ID ambiguity and storage failures. A `PrefixScope` argument states which
  rows count: one namespace or all of them, and live rows only or soft-deleted ones too. Rows
  outside the scope neither match nor make a prefix ambiguous; any other selection policy stays
  with the caller.
- `khive-retrieval::fuse_two_stage` combines ordered engine arms before vector/text fusion,
  checks both strategies even on empty input, preserves the candidate union without a final
  limit, and accepts an async custom-executor adapter without a runtime dependency.
- Runtime `vector_search_in`, `knn_in` and `rerank_in` bind queries to an explicit engine,
  checking its dimensions and finite coordinates even for empty requests. Existing methods
  remain single-engine compatibility delegates to the configured first/default engine.
- `khive-fs` adds bounded directory-name listing and descriptor-relative tree enumeration with
  caller filters, explicit depth and entry caps, and optional within-root symlink following.
  Caps count hidden and non-UTF-8 entries and refuse overflow instead of truncating results.
- `kkernel kg import` accepts `--format bibtex` and `.bib` files, streaming bounded
  entries into document/paper records with authors properties, `@string` expansion
  and crossref edges. Malformed entries report skip counts and optional warnings;
  fatal source errors refuse the import before the target database opens.
- `khive-runtime::BackendHandle` provides five required core capabilities and optional per-binding
  vector, sparse, and text factories. SQLite construction performs no storage operation; first use
  retains existing readiness and repair, and unavailable retrieval tiers return named errors (#4706).
- `brain.auto_feedback(signal="unjudged")` records attributed serve telemetry
  without training or consuming a serve-ledger grade. Later caller-judged
  auto-feedback with the same scorer/serve pair commits its grade and posterior
  update exactly once; manual feedback behavior is unchanged.

### Changed

- `memory.recall` with `fusion_strategy="keyword_only"` no longer embeds the query or searches
  the vector index, and `fusion_strategy="vector_only"` no longer runs the full-text search.
  The saved work was most of the cost of a `keyword_only` recall that finds no text match.
  `keyword_only` no longer applies the vector `min_raw_relevance` floor; its hits carry
  `raw_score: null` and `score` is the composite; rank order is unchanged. Widening re-runs
  only the arm the strategy keeps and stops when that arm is exhausted. A `keyword_only`
  recall therefore never reports `degraded`, and a verbose `keyword_only` request on a
  multi-model store returns the ordinary shapes instead of the `vector_candidates_per_model`
  envelope, since no vector recall ran.

- A `keyword_only` recall whose query the embedder cannot embed now returns its text hits
  instead of failing with `recall: all embedding engines failed`, and a `vector_only` recall
  whose full-text table is unreadable now returns its vector hits instead of failing.

- `memory.recall` leaves an English-only embedding model's vector list out of fusion when the
  query is CJK-dominant (its CJK characters outnumber its other letters). Today that model is
  `all-minilm-l6-v2`, which maps most CJK characters to `[UNK]`, so its candidates for such
  queries carry no signal. The list gets weight zero under every strategy that fuses
  per-model vector lists, but only when another model contributed a candidate and the request
  does not name `embedding_model`. English and mixed queries fuse as before. The
  `enable_cjk_fts_bypass` documentation now states what the flag does: it skips term selection
  in the FTS gather path and is read only when FTS gather is enabled.
- `db_diagnostics` no longer fails as a whole when the request's read deadline arrives. The
  backends already inspected are returned, every remaining backend's `error` starts with
  `not inspected: request deadline`, and the new root field `complete` is `false`. Backend
  inspections stop slightly before the deadline (a tenth of the remaining time, at most two
  seconds) so the partial report reaches a client whose own deadline started first. A
  cancelled request still fails. When `backend` selects a database, the root fields describe
  that database rather than main.
- `khive_db::diagnostics::collect_with_runtime_audit_metrics_for_process_interruptibly` and
  `KhiveRuntime::db_diagnostics_for_opened_backend_with_audit_metrics` take a trailing
  `collect_size_composition: bool`; pass `true` for the previous behavior.
  `khive_db::diagnostics::DbDiagnostics` gains the public fields `page_accounting` and
  `page_accounting_error`; direct struct constructors must supply them.
- A stdio MCP host that forwards to the daemon is now strict by default whenever a daemon
  socket or PID file exists, or existed when the request arrived: a request that would
  have fallen back to local dispatch is refused with its reason code (`no_socket`,
  `config_mismatch` and the rest), as under `KHIVE_DAEMON_STRICT=1`. `KHIVE_DAEMON_STRICT=0`
  (or `false`, `no`, `off`) restores the fallback; with neither file on disk the quiet
  fallback is unchanged; `KHIVE_NO_DAEMON=1` remains the way to run without a daemon.
- A daemon that is alive but does not answer in time now returns `reason: "daemon_slow"`
  with `phase: "before_dispatch"` (nothing sent, `not_committed`, retry is safe) or
  `phase: "after_write"` (`unknown`; read state before any re-send) and the elapsed wait.
  A connection lost after the request was sent returns `daemon_connection_lost`, and an
  unreadable response `parse_failure`; all three post-write outcomes stay terminal.
  `bridge.diagnostics` reports `daemon_slow` counts per phase, outside `fallback_total`.
- Client daemon recovery acts on one rendezvous. With exactly one of `KHIVE_SOCKET` /
  `KHIVE_PID` set and a socket that does not answer, a request is refused with
  `reason: "rendezvous_split"` (`not_committed`) instead of reading the other half's PID
  file and signalling the daemon it names. A client also never signals a live daemon on a
  rendezvous a supervisor marker claims: it returns `supervised_daemon_unresponsive`
  (`not_committed`) naming the pid, the marker's job and the marker path.
- The daemon writes `<pid file>.exit` (`running` after it claims the PID file, `exited`
  with the reason and the pid that sent the shutdown signal), logs the previous record and
  the effective `RLIMIT_NOFILE` at WARN on every boot, and logs its shutdown at WARN.
- Each pooled SQLite connection now keeps an 8 MiB page cache instead of 64 MiB. The
  cache is per connection and on the heap, so a process with many connections paid the
  old size many times over. `KHIVE_SQLITE_CACHE_KIB` (512 to 1048576) and
  `KHIVE_SQLITE_MMAP_BYTES` (0 to 2^40, `0` disables memory-mapped reads; default 1 GiB)
  override the two settings; a value outside its range is logged and ignored.

- A stdio MCP host that forwards to the daemon no longer runs the legacy quarantine
  original repair at boot, whether it serves one store or several. The daemon runs
  it before it serves; the census read every message row on every backend, so each
  client start spent seconds pulling the stores through the page cache. The repair
  itself now stops after its first census when nothing is unowned, instead of
  reading the roster twice more to change nothing, and reports how many passes it
  made.
- Upgrade the shared `rmcp` dependency to 2.2, including its security and transport
  cancellation fixes. MCP, mounted tools and CLI consumers keep their existing
  feature configuration; MCP result tests use the renamed `ContentBlock` API.
- An oversized stdio line now receives Invalid Request (-32600, no id) instead of
  Parse Error (-32700): rmcp 2.2 ignores syntactically invalid JSON without
  replying. The line cap, drain and next-request recovery are unchanged.
- `khive-retrieval` weight updates and batch reads now accept `&dyn SqlAccess`
  instead of a raw SQLite connection. Pass the migrated backend's SQL access handle;
  updates and audit rows commit together through its writer route, and read-only
  handles refuse updates. Storage failures use `PersistError::Storage`.
  Core migrations now install `atom_weights` and `weight_events`; the standalone
  `init_weight_schema` bootstrap remains available for compatibility.
- Lattice dependencies move from 0.9.0 to 0.12.0 (`lattice-embed`, `lattice-inference`,
  `lattice-fann`). Moodboard descriptors now report inference version 0.12.0, so their
  fingerprints and model keys change and existing moodboard vectors need reindexing;
  preference bundles trained under 0.9.0 fail closed on load and need retraining. BLAKE3
  no longer runs with the `pure` backend: std members enable `blake3/std` directly.
- `khive-vamana` greedy search keeps its candidate list sorted and bounded: each neighbor is
  placed by binary search and the next candidate to expand is read from a cursor, instead of
  re-sorting the whole list and scanning it for the nearest unexpanded entry after every
  expansion. Candidates with equal SQ8 distance now order by node id rather than by exact f32
  distance; the exact f32 re-score of the final list still decides the returned top-k. An
  index built after this change can differ from one built before it where SQ8 distances tie.

- Public brain posterior folds use the shared filter and map combinators, preserving
  reducer state, standalone section-feedback handling and offered-event counts.
- Pool configuration, WAL ceiling policy and test-store guards move into an internal
  configuration module while preserving public paths, defaults and refusal behavior.
- Vamana v2 saves use one checkpoint-owned publication boundary: metadata is
  published and synced through the shared Unix helper before the four staged
  segments are promoted. Sidecar reads and cleanup share component-name conversion,
  preserving their refusal policy and native I/O errors (Refs #4498).
- Blob and WAL-pin publication use the shared descriptor-relative rename helper; blob-root
  verification uses the shared file identity type, preserving held handles and durability barriers.
- Vamana checkpoint staging, auxiliary sidecars and external-ID sidecars share Unix
  descriptor-relative atomic publication helpers. Checkpoints retain their separate metadata
  commit and segment promotion boundaries, stale-entry policies and I/O diagnostics.
- Git cursor inspection and annotation repair now share the bounded snapshot query, preserving
  their separate size limits, refusal messages and exact stored cursor bytes.
- Session mirror enable flags now use the shared boolean parser: `on` and surrounding
  whitespace on recognized true values enable the configured source. All four flags still
  default to disabled; the separately default-enabled backfill flag keeps its existing parser.
  Session maintenance uses shared typed SQL row accessors while preserving its error messages
  and rejection of negative counts.
- MCP configuration fingerprinting and verb catalog helpers now live together in the server
  config module, preserving public entry points, daemon identity values, and catalog output.
- Extract blob garbage-collection ownership and database lock handling into a
  private module while retaining the existing public API and lock behavior.
- `khive-db` moves checkpoint escalation and transaction-age state into a dedicated
  module, preserving the public `khive_db::checkpoint` paths and state-machine behavior.
- Extract runtime daemon wire frames and framing into a private module while preserving public paths,
  protocol constants, error normalization, and source-reader coverage.
- Move MCP server state, registration errors, and stdio settings into a dedicated
  core module, preserving public server entry points and existing function bodies.
- Split the `kkernel exec` run paths into a private module while preserving the public entry point,
  test module paths, and tracing targets.
- Entity create, claim, ordinary update, bulk, and direct code ingest now share manifest-aware
  candidate admission. For an admitted candidate, the entity, runtime stamp, required indexes,
  attachments and exemption audit commit together. Production manifests remain empty; non-empty
  fixtures are test-only. Notes and administrative/atomic updates retain their existing gates.

### Fixed

- The secret gate treats a label ending in `_token` as a credential label, so a UUID or opaque
  value assigned to `access_token`, `refresh_token`, `session_token` or any other `*_token` label
  is refused the way one assigned to `token` is. Pagination and sync cursors (`next_token`,
  `next_page_token`, `page_token`, `pagination_token`, `continuation_token`, `resume_token`,
  `sync_token` and a few others, matched as the whole label) stay allowed, as does the sealed
  `visibility_token` receipt in a quoted `memory.remember` response. The label directly before a
  repository revision URL or a LaTeX fragment follows the same rule.
- The daemon registers its signal-sender recorder before its shutdown signal streams, so the
  exit record names the sender of a SIGTERM or SIGINT instead of intermittently writing
  `sender_pid=unknown`. Registering the recorder for a signal that already has a handler is
  logged on `khive.boot`.
- On a database without `sqlite_stat1`, an ID-filtered event read (including the events-split
  store's check of each new audit batch against the legacy store) and the schedule
  creator-provenance lookup now seek the primary key and `idx_schedule_creator_provenance`.
  Before, both walked every event of the namespace in `created_at` order.
- Volume-lease waiters acquire in FIFO order without changing deadline or re-entry errors.
  File-backed kkernel test fixtures use private lock directories to avoid unrelated contention
  (#5087).
- `kkernel kg export` checks file sync and removes its own temporary after a write, sync or
  rename failure. On Unix it publishes through shared atomic publication: it refuses an existing
  temporary instead of replacing it, keeps the original filename bytes, creates the file with
  mode 0666 under the umask and syncs the parent directory after the rename. Existing shared
  staging policies keep mode 0644 and their behavior (#5068).
- Named-vector and memory session exact search select equal-distance boundary hits by
  subject UUID before limiting candidates, keeping their order stable across database reopen.

- `kkernel kg init` now creates the canonical `.khive/config.toml` with valid engine settings,
  preserves existing project configurations, and refuses the obsolete config path before writing
  scaffolding. Only the exact old generated ignore file is migrated to the canonical filename.

- Identifier splitting restores acronym boundaries in `DBUsers` and `APIUsage` while keeping
  terminal plural suffixes in `APIs`, `IDs`, `URLs`, and `APIsFoo`. `URLsafe` now splits as
  `ur`, `lsafe`; `XMLIsEmpty` follows the dictionary-free rule as `xmlis`, `empty` (#5103).
- `comm.read` preserves typed storage errors from its initial message lookup, including
  admission-timeout code, stage, and retry guidance. Bulk read and mark-read validation
  retain the same error source without marking messages after a failed lookup. (#4958)
- GTD status and priority refusals now mask credential-shaped values with the existing secret
  masker. Plain invalid values, accepted-value hints, and error kinds remain unchanged.
- `kg_name` and `IdentifierTokenizer` keep plural acronyms such as `APIs`, `IDs` and `URLs`
  whole (a terminal lowercase `s` after an acronym), while still splitting acronym-to-word
  boundaries such as `XMLParser`, `HTTPServer` and `XMLToJSON`.
- Knowledge atom list, count, cursor, coverage, and search now share import/delete's exact
  decoded domain-tag rule, preserving legacy malformed-tag handling. Near-marker atom tags
  remain visible, and an additive migration rebuilds the cursor index without rewriting rows.
- `git.push` accepts the optional boolean `force` validation field and refuses
  `true` with `force_denied` before transport. False and omission retain ordinary
  push behavior; null and non-boolean values return `invalid_params`.
- Pack schema registration now checks table ownership in every statement of a schema entry,
  refusing collisions before applying any DDL. Semicolons inside quoted names, strings, and
  comments remain part of those tokens.
- Pack-version regressions compare each linked pack with its factory's declared version and cover
  independent factory versions through the production JSON and human list formatter (#5086).
- Finding create/update and findings-file ingestion mask credential-shaped rejected enum values
  while retaining ordinary values, error kinds, and accepted-value lists (Refs #4585).

### Breaking (Rust crates)

- Memory's `RecallFtsGatherMode` now re-exports the canonical storage `TextGatherMode` instead of
  declaring a separate enum. Its public path, variant imports, `Copy` behavior, serialized config,
  and search options remain supported; code depending on the old nominal type identity must adapt.

- `khive-runtime` removes `RuntimeError::Sqlite`; concrete backend failures now use
  `RuntimeError::Storage`, retaining typed driver sources and the existing capacity,
  retry, and writer-settlement wire codes. Callers matching the removed variant
  should inspect `StorageError` instead. Typed policy reasons now report `Storage`,
  rendered backend messages use the storage envelope, and direct writer-checkout
  failures carry `sql`/`runtime` capability/operation context instead of nulls.
- `khive-runtime` accepts ordered peer `[[engines]]` entries with `name`, unit-default
  `weight`, and checked `dims`. `EngineConfig` replaces `model`, `default`, and
  `fusion_weight`; `RuntimeConfig` adds an authoritative optional peer list and
  `KhiveConfig` records an explicit empty list. Legacy TOML is converted with its
  former default first and canonical provider/index names preserved. Duplicate aliases,
  storage-key collisions, mixed schemas, invalid dimensions, and weights that are not
  applied by every retrieval path fail explicitly. Startup checks built-in provider
  dimensions; custom provider binding remains unavailable pending its startup integration.
  Direct struct literals and exhaustive `ConfigError` matches must be updated.
  Use `disable_embedding_models()` to clear peers and legacy projections together.
  Daemon reuse now requires the same ordered engine configuration.
- `khive_db::diagnostics::ReaderContentionDiagnostics` adds `reader_discards`; direct struct
  constructors and exhaustive destructurings must account for it. The `db_diagnostics` response
  now exposes this cumulative pool counter beside `reader_replacement_open_failures`, including
  successful reader recycling without changing pool behavior.
- `khive-retrieval`'s `fuse_search_results`, `hybrid::fuse_labelled_scored`, and
  `DualIndexRouter::merge_results` now return `Result<Vec<_>, khive_fusion::FuseError>`;
  callers must handle or propagate failures. Invalid weighted-RRF parameters, source counts and
  score overflow now propagate through memory recall instead of appearing as no results, including
  empty candidate sets. The checked helper keeps its `RetrievalError` result type, and existing
  unchecked `Weighted`/`Custom` fallback behavior is preserved.
- `khive_storage::NoteFilter` adds `max_created_at`, `max_expires_at`,
  `include_deleted`, `expiry_fallback` and `time_order`; exhaustive struct literals
  must add them or use `..Default::default()`. `FilterOp` adds
  `MissingNullOrSpaceEmptyText` and `TrueOrTextTrue`; exhaustive matches must handle
  both. Typed expiry fallback and native timestamp ordering preserve complete
  legacy cleanup predicates before LIMIT. The `created_before` / `expires_before` builders use
  inclusive Unix-microsecond bounds, and `include_deleted` affects reads only.
  Existing serialized filters retain live-only, unbounded defaults.
  `AttachmentStore::delete_attachment_if` adds a conditional ID/role/substrate/ref
  delete with an `Unsupported` default and an atomic SQLite implementation;
  comm cleanup adoption remains separate.

- `KhiveRuntime::list_embedding_models` now returns runtime-owned `EmbeddingModelRecord`
  values with all twelve persisted registry fields. Rust callers use `dim` instead of
  `dimensions` and the `EmbeddingModelStatus` enum instead of a status string. Status serde
  values remain lowercase; `kkernel engine list/status` retain their seven-field JSON shape.
  Invalid required fields, unknown statuses and invalid non-NULL optional dimensions/UUIDs
  are skipped with a warning. Existing optional timestamp decoding still maps non-integers
  to `None`; reads never fabricate missing identity or lifecycle history.
- Symmetric-edge runtime updates now use the guarded `GraphStore` capability. Direct-fallback
  backend failures carry `graph`/`update_edge` operation context, and blocking-task join failures
  return `RuntimeError::Storage` instead of `Internal`; reasons and rendered prefixes on those paths
  change. Concrete causes and writer-settlement distinctions are retained. Backends without the new
  transaction method explicitly return `Unsupported`.
- `khive_runtime::AtomicOpPlan` adds `FinalizeEntity` for runtime-owned entity admission.
  Downstream exhaustive matches must handle the new variant. Its plan has no public constructor;
  direct ingest uses `EntityCandidateContext` and `try_commit_manifest_entity_candidate`.
- `khive-fusion` adds `WeightedRrf { k, weights }`, positive-weight validation, and weighted-RRF
  fusion errors. This is source-breaking for consumers with exhaustive matches on
  `FusionStrategy`, `FusionStrategyError`, or `FuseError`; update those matches to handle the new
  rank-based strategy and its validation errors. Weighted RRF checks positive finite weights and
  source-count alignment, preserves empty source slots, and errors when a fused score exceeds the
  finite deterministic-score range.
- Breaking Rust API change: `khive_types::RerankExecutedPayload::model_id` is now
  optional, and the payload adds `reranker`, `query_id`, `tiers`, `ignored_weights`
  and `unidentified_candidates`. Direct constructors and exhaustive destructurings
  must account for those fields. Stored events without a discriminator still decode
  as native reranks; weighted memory reranking does not invent a model identity.
- `khive-storage` adds `StorageError::SqliteWrite` and `khive-db` adds
  `SqliteError::{Write, WriteSettlementUnknown}`, carrying native SQLite write evidence
  (`SqliteWriteFailure`: stage, primary and extended codes, settlement flag). Exhaustive matches
  must handle the new variants, `SqliteWriteFailure` literals must include every field, and
  `EventsResponse::Error` literals need the new optional `sqlite_write_failure` field. On the
  wire, a native `BEGIN` refusal now reports `code`/`stage` `sqlite_begin_busy` instead of
  `writer_task_begin_busy`, with retryability unchanged; without native evidence the code stays
  `writer_task_begin_busy`. A definite native write failure reports its stage as `code` and
  `stage`, with `sqlite_write_stage`, `sqlite_primary_code` and `sqlite_extended_code` beside it.

## [0.11.0] - 2026-10-08

### Changed

- Breaking Rust API change: `khive_vamana::VisitedSet` (also `khive_vamana::graph::VisitedSet`) is
  now a re-export of `khive_types::vector::VisitedSet`, the visited-node tracker shared with the
  HNSW index. The path still resolves, but it names a different type than 0.10.0 did, so a consumer
  that implemented a trait for the old type or depended on its crate identity adjusts to the shared
  one.
- Breaking Rust API change: `khive_storage::StorageError::WriterTaskTerminated` and
  `khive_runtime::events_split::WireWriterTaskFailure::TaskTerminated` each gain a field,
  `sqlite_full_codes: Option<(i32, i32)>`. Neither enum is `#[non_exhaustive]`, so a downstream
  pattern that names either variant without `..`, and a literal that builds either variant, no
  longer compiles. Add `..` to the pattern. Build the storage variant with the new
  `StorageError::writer_task_terminated(request_state)`, which leaves the field `None`, or set the
  field in the literal. On the events socket the field is omitted when it is `None` and defaults to
  `None` when absent.
- Breaking Rust API change: `khive_storage::entity::EntityFilter` gains `property_equalities` and
  `tombstones`, and `khive_storage::event::EventFilter` gains `outcome` and `payload_equalities`.
  Neither struct is `#[non_exhaustive]`, so an external struct literal that lists every field no
  longer compiles; end it with `..Default::default()`. A serialized filter from 0.10.0 still
  deserializes, and the new fields default to the earlier behavior: live rows only, with no outcome
  or JSON restriction.
- The `kkernel` git annotation repair preview now reads commit notes and project links for the
  acknowledged SHAs in batches of up to 900 SHAs, where it ran two queries per SHA. The class
  assigned to each SHA and the preview hash are preserved; 2,000 SHAs take six lookup reads.
- Entity updates now distinguish an omitted `description` from an explicit `null`: omission
  keeps the stored value, `null` clears it, and an empty string stays a concrete value. Before,
  `description: null` was a no-op. Canonical and atomic updates also refuse a present `salience`
  or `decay_factor`, `null` included, on an entity or edge target, where it used to be ignored;
  the record is left unchanged and the refusal comes before any sibling field is applied.

### Added

- `khive_types::vector` adds explicit f32 byte codecs: `encode_f32_le` and `decode_f32_le` for
  portable little-endian bytes, `encode_f32_native` and `decode_f32_native` for the host-order
  layout that sqlite-vec stores, and `VectorCodecError`, which the decoders return when the input
  is not a whole number of 4-byte values. `khive-storage` re-exports all five.
  `VamanaIndex::to_bytes` now writes the vectors segment of its portable container as
  little-endian on every target; the bytes are unchanged on little-endian hosts.
- `khive_fs::fd_relative::FileIdentity` reports the device and inode of an open file
  (`FileIdentity::of`) or of an entry under a held directory (`FileIdentity::at`, which identifies
  a final symlink itself). Equality compares the objects seen by each call and does not guard
  against later replacement or inode reuse. Unix only.
- `khive_fs::fd_relative::unlink_at` removes a file or symlink entry under a held directory
  without following it and refuses a directory. `rename_at` renames an entry between two held
  directories with the kernel's ordinary replacement semantics. Neither syncs the directory. Unix
  only.
- `khive_fs::directory_walk::open_dir_nofollow` opens a directory read-only and refuses a symlink
  as the final component. `khive_fs::opened_file::open_regular_file_nofollow` does the same for a
  regular file, and refuses a FIFO or other non-regular file without waiting on it.
  `directory_walk::read_link_at` is now public, returns a `PathBuf`, and reports a target that
  fills the `PATH_MAX` buffer as `InvalidData`. Unix only.
- `khive_fs::fd_relative::open_file_at` opens one writable entry, write-only or read-write, under
  a borrowed directory descriptor. `OpenFileOptions` sets the creation policy through `Create`
  (`No`, `IfMissing` or `Exclusive`), an optional non-blocking flag, and the creation mode, which
  the umask filters. It always refuses a final symlink and the names `.` and `..`, sets
  close-on-exec, and never truncates existing contents. Unix only.
- Entity and event filters in `khive-storage` can match stored JSON and liveness.
  `EntityFilter::property_eq` and `EventFilter::payload_eq` require SQL JSON equality on the
  stored properties or payload for a `$.field[.subfield]` path, and the SQLite stores refuse any
  other path as invalid input. `EventFilter::outcome` matches one event outcome.
  `EntityFilter::include_tombstones` and `EntityFilter::tombstoned_only` select
  `EntityTombstones::All` or `EntityTombstones::Only`; the default stays live rows. `khive-db`
  adds `StorageBackend::list_namespaces(kind, NamespaceLiveness)`, which lists the sorted, distinct
  namespaces that hold records of one exact kind across entities, notes and events.
- `khive_storage::SqlStatement::new(sql, params)` builds a statement without a diagnostic label,
  and `SqlStatement::labelled(label)` sets or replaces the label.
- `khive_storage::SqlRow` adds typed accessors. `uuid` and `opt_uuid` read a native UUID or UUID
  text. `f64` and `opt_f64` read a float or convert an integer. Each returns `SqlColumnError` for
  an absent column, an invalid value or another SQL variant, and the `opt_` forms return `None`
  for SQL NULL. `text_or_none` and `i64_or_none` return `None` for anything that is not text or an
  integer.
- `SqlReader::count(statement)` runs a count statement and returns its nonnegative integer scalar
  as `u64`. A negative value, a missing row, NULL or a non-integer scalar returns
  `StorageError::Internal`. It is a provided method, so existing `SqlReader` implementors need no
  change.
- `khive_db::env` is a new public module of environment readers. `env_parse_or` parses a variable
  into any `FromStr` type and falls back to a default when the variable is missing, not Unicode or
  unparseable. `env_flag` reads a trimmed, case-insensitive boolean (`1`, `true`, `yes`, `on` and
  their opposites) with a default. `cached_env_flag` fixes a flag at its first read in a
  caller-supplied `OnceLock`. The pool settings and the drain timeout read their environment
  variables through it with the same parsing as before.

### Fixed

- `kkernel reindex` now walks entities and notes with a stable cursor instead of a numeric offset.
  A record written during the run is visited once, and the pass continues after a record is
  soft-deleted at a batch boundary.
- When SQLite reports a full disk (`SQLITE_FULL`) and the failure ends an admitted write
  transaction and retires the writer task, the error now carries `sqlite_disk_full` with the
  primary and extended SQLite result codes. It still reports `request_state`
  `side_effects_unknown`, `task_terminated: true` and `retryable: false`. Before, the same failure
  reported a generic `writer_task_terminated` with no SQLite codes. A commit failure whose rollback
  succeeds keeps its existing request-failed form.
- Bulk `link` now validates every entry, including one that repeats an earlier entry's source,
  target and relation. Before, such a repeat was counted as skipped without checking its weight,
  metadata or endpoint rules. In the default atomic mode an invalid repeat now refuses the whole
  batch. With `atomic=false` it is reported in `errors` and counted as failed, and an entry that
  failed no longer reserves its key, so a later valid entry for the same edge, such as one with
  `resurrect=true`, is applied.
- `kkernel kg validate` exits with status 2 when the rules file is malformed TOML or uses the
  unsupported YAML format (`.yaml` or `.yml`), as ADR-034 specifies. Before, both exited with
  status 1, the same as a graph rule violation. An unreadable rules file and graph rule violations
  keep status 1.
- `exec.tree_put` now rejects an edit whose `delete` is not a boolean with
  `edits[N].delete must be a boolean`, and publishes nothing. Before, any value other than `true`,
  such as the string `"true"`, counted as not deleting. An omitted or `null` `delete` still means
  no delete.
- A task update that sets `due` together with both `due_timezone` and `timezone` now validates
  both zone names, and a malformed one refuses the whole update. Before, a valid `due_timezone`
  hid an invalid `timezone` and the update succeeded. When both are valid, `due_timezone` still
  wins.
- `knowledge.upsert_atoms` no longer treats an atom as a domain mirror because one of its tags
  merely contains the text `type:domain`. Tags such as `type:domain-extra` or `prefix:type:domain`
  now allow both the slug upsert and the properties-only update, while an exact `type:domain` tag
  still refuses the update. Tag text that is not a JSON array of strings keeps the earlier
  substring check.
- Code source ingest (`code.ingest`) of a folder with no governing manifest, reached by a path
  that ends in `..`, now names the project after the folder it resolves to. Before, the project
  name came from the literal path text, so the same folder spelled `project/child/..` and
  `project` recorded a different `source_project`. Both spellings now agree.
- `schedule.schedule` now checks the `entity_kind` and `note_kind` of a scheduled singleton
  `create` action by the rule `create` itself applies. An empty string, or a value that is neither
  a string nor null, is refused with the same error `create` returns, even when the other kind is
  the one being created. Before, a non-string value was ignored when the action was scheduled. The
  refusal comes before any schedule is written.
- `git.digest` now refuses a `project` argument that is not a string, with
  `project must be a string when provided`, and writes nothing to the graph. Before, a non-string
  value was ignored and the digest ran against an automatically resolved or created project
  anchor. An omitted or `null` `project` still resolves the anchor automatically.
- `comm.thread` now refuses an `after` cursor that resolves to a note which is not a message, with
  the existing `does not resolve to a message` error. Before, any note id was accepted as a cursor.
- Errors from opening the database backend now name it. A failure to create the database
  directory, or to open the in-memory store, begins with `backend main:`.

### Restored

- The retrieval surfaces removed in 0.10.0 are back, unchanged from 0.9.x, as the base for
  their integration work: `KhiveRuntime::hybrid_search_with_strategy`;
  `khive_retrieval::hybrid::dual_index` (`DualIndexRouter`, `DualIndexConfig`,
  `DualIndexStrategy`); `khive_retrieval::query_ir` (`QueryNode`, `FuseStrategy`,
  `FilterPredicate`, `RerankMethod`); `khive_retrieval::metrics` (`MetricEvent`,
  `MetricValue`, `MetricsSink`, `NoopSink`, `RecordingSink`); and the `persist` feature with
  the `persist`, `replay` and `weights` modules (`RetrievalPersistence`, `PersistenceStats`,
  `PersistError`, `ShadowValidationConfig`, `ShadowValidationResult`, `ShadowMetrics`). A
  0.10.0 consumer that migrated away from any of these keeps working; the removal entries
  below describe 0.10.0 only.

## [0.10.0] - 2026-10-07

### Removed

- Five public `khive-runtime` methods that returned only a vector or a record and so hid
  embedding-input truncation are no longer public entry points. This is a source-breaking change
  for an out-of-tree Rust consumer. `KhiveRuntime::embed_document_with_model` is removed; migrate
  to `embed_document_with_model_outcome`. `KhiveRuntime::create_entity`,
  `KhiveRuntime::update_entity` and `KhiveRuntime::update_note` are no longer public; migrate to
  `create_entity_with_embedding_report`, `update_entity_with_embedding_report` and
  `update_note_with_embedding_report`. The `create_notes_atomic` re-export is dropped from the
  crate root; migrate to `create_notes_atomic_with_report`, which keeps the same all-or-none note
  write and adds the aggregate report.

### Changed

- Breaking Rust API change: `khive-channel-node::ReceiptRejection` now aliases
  `khive_channel::ReceiptRejectionReason`; local `PinUnavailable` and `SourceUnavailable`
  failures use `ReceiptVerification::Unhandled(ReceiptReadFailure)` instead of rejection.
  Poll/status callers must retain the receipt cursor for those read failures. Submission
  pin or outbound-record read failures return transient transport errors; retain the
  pending message and retry when local state is available.
- Breaking Rust API change: `khive-channel::SendOutcome::RecipientStored` and
  `RecipientQuarantined` now carry `VerifiedRecipientReceipt` instead of
  `DeliveryReceipt`. Verify with the pinned recipient key through
  `VerifiedRecipientReceipt::verify` and inspect the payload through `receipt()`.
  `VerifiedRecipientReceipt` and `ReceiptVerificationError` move from
  `khive_runtime::comm_transport` to `khive_channel`; update those imports.
- Legacy write methods that previously returned `Ok(record)` when the embedder bounded their input
  now return an error that carries `committed=true`, the committed `record_id` and the serialized
  truncation report, with `retryable=false`. The stored record is complete, so reconcile by
  `record_id` rather than retrying the mutation. The affected methods are
  `create_entity_with_attachments`, `create_note`, `create_note_with_embedding_content`,
  `create_note_with_decay`, `create_note_with_decay_for_embedding_model` and
  `update_entity_if_unchanged`. Input within the embedder limit keeps the previous return value.
  Report-aware counterparts return the record and the report together:
  `create_entity_with_attachments_and_report`, `create_note_with_embedding_content_and_report`
  (pass `None` for the default note path, which also replaces `create_note`),
  `create_note_with_decay_and_report`, `create_note_with_decay_for_embedding_model_and_report` and
  `update_entity_if_unchanged_with_embedding_report`.
- `embed_document`, `embed_document_batch_with_model` and `embed_document_batch` now return an
  error when the embedder bounds any input. Use `embed_document_outcome`,
  `embed_document_batch_with_model_outcomes` or `embed_document_batch_outcomes` to receive the
  bounded vectors with their byte counts.
- `memory.remember` retains its visibility token while disclosing bounded embedding input on a
  fresh keyed or unkeyed write. An identical keyed replay keeps the original fences and reports
  the truncation computed for that content. Receipt-only Rust entry points remain available, and
  report-returning entry points are added.

- Fresh, uncorrelated inbound email now defaults to the `channel:email` mailbox
  when `KHIVE_EMAIL_DEFAULT_ACTOR` is unset or blank. Deployments currently
  reading new mail from `local` must configure a `channel:email` serving actor
  with `[actor].mailbox_readers` and select that mailbox, or explicitly set
  `KHIVE_EMAIL_DEFAULT_ACTOR=local` to retain the previous routing. Correlated
  replies still route to the original sender.
- `khive-retrieval` no longer compiles `khive-hnsw`, `khive-bm25` or `khive-db` by default. The
  `khive-hnsw` and `khive-bm25` types it re-exports at the crate root (`HnswIndex`, `HnswConfig`,
  `Bm25Index`, `Bm25Config` and the rest) are now behind the new `hnsw` and `bm25` features, so a
  Rust consumer that uses them must enable the matching feature. `persist` implies both and
  `checkpoint` implies `hnsw`, so those consumers need no change. `khive-db` is now a
  dev-dependency only.

## [0.9.0] - 2026-09-27

### Removed

- `KindHook::prepare_note_update`, the trait method that sequenced a pack's
  `normalize_note_update` and `validate_note_update`. The registry now runs the two
  halves in that order at its single dispatch site, so a pack implements the halves
  and cannot express an order. This is a source-breaking change for an out-of-tree
  `KindHook` that overrode the removed method: such an impl no longer compiles, and
  the migration is to move its normalization into `normalize_note_update` and its
  checks into `validate_note_update`. There is no compatibility path, because an
  override of the sequencer is the thing being removed: it silently replaced the
  validator call along with the order.

### Added

- Chunked blob uploads: `blob.begin`, `blob.put_part`, `blob.commit` and
  `blob.abort` stage an object across sequential parts and publish it under the
  BLAKE3 reference the completed bytes hash to, so an object larger than one
  request can be stored without holding it in a single message. Staged uploads
  are bounded, 128 concurrently and 16 per actor by default, overridable with
  `KHIVE_BLOB_UPLOAD_MAX_ACTIVE` and `KHIVE_BLOB_UPLOAD_MAX_PER_ACTOR`; a caller
  past either ceiling is refused by name rather than allowed to accumulate
  staging entries.

- The `web` pack's verb surface (ADR-191, superseding ADR-175): `web.fetch`, `web.extract`,
  `web.ingest`, `web.search`, and `web.refresh` fetch, parse, and search live HTTP(S) content
  under an egress policy (address-class checks, an optional host allowlist, scoped credentials,
  a bounded request-header set, and byte/time/result-count ceilings), replacing the prior
  pack's local-manifest-only `web.ingest`. New `site`/`page`/`resource` entity subtypes and the
  `links_to` edge relation support the ontology; identity is deterministic by canonicalized
  address, so an unfetched link target and its later-fetched body are the same row.

- A new Python client package, `khive-py` (`python/`): a unified record interface
  (id/kind/namespace/properties/metadata/tags/lifecycle timestamps, with kind as
  the universal discriminator) over the daemon's Unix-socket wire, with a
  weighted-incidence model underneath it — an edge is a record plus N
  incidences, so a binary edge is the two-incidence special case rather than
  the schema, `link()` takes `source_weight`/`target_weight`, and `hyperlink()`
  takes an explicit member list. It also ships an `HttpTransport` /
  `AsyncHttpTransport` for a khive-cloud deployment with typed errors
  (`AuthError`, `RateLimited`, `BadRequest`, `ServerError`), an MCP session
  helper, an `AsyncSession` over the local daemon socket for callers already
  inside an event loop, a typed `Session.recall`, and a `khive-cloud` console
  script (`whoami`, `exec`, `tools`, `health`) whose credential comes only from
  `KHIVE_CLOUD_API_KEY` and is never echoed, including when a server response
  reflects it back.

- A new `tool` pack (ADR-180) and `exec` pack (ADR-181), both loaded by
  default: a policy-gated registry for tools, skills, plugins and verbs
  (`tool.suggest`, `tool.request`, `tool.grant`, `tool.check`, and more)
  joined to graph capability concepts by `implements` edges, with asynchronous
  grant approval and a fast path for a pre-granted tool; and sandboxed tool
  execution over content-addressed trees (`exec.tree`, `exec.tree_get`,
  `exec.tree_diff`, `exec.tree_put`, `exec.run`, `exec.receipt`, `exec.runs`,
  `exec.events`, `exec.identity`) under a seatbelt profile built from
  configured read roots and resource limits, recording a receipt for every
  outcome including refusals.

- Git dev-loop verbs (ADR-182): local, receipted `git.checkout`, `git.diff`,
  `git.branch`, `git.commit`, `git.receipts`, `git.reconcile`, `git.status`,
  `git.log`, `git.init`, and `git.update_ref` (a compare-and-swap move of a
  branch to an existing commit); guarded remote `git.push`, `git.pr_open`,
  `git.pr_review`, and `git.pr_merge`, which prove fast-forward ancestry,
  push with an explicit `--force-with-lease`, and write a durable receipt for
  every attempt including refusals. A `git_write.repositories` row may set
  `merge_refusals = ["opener", "last_pusher"]` to refuse a merge dispatched by
  the pull request's own opener or by the account that pushed the head being
  merged. An operator may name a configured git executable
  (`git_write.program`) for the write surface, and a repository mapping may
  target an explicit local push destination instead of a remote platform.

- Ordered streams and keyed, versioned notes (ADR-172, ADR-174): `stream.append`,
  `stream.read` and `stream.stat` give a run dense, gapless per-stream sequence
  numbers with a conditional `expected_seq` append and a lease fence against
  competing writers; `create`, `get`, `update` and `list` accept a caller-chosen
  `key` so a note can serve as a durable, addressable head, and `update` accepts
  `expected_version` for compare-and-set instead of last-write-wins; a write may
  also carry a fence naming another key, kind and expected version, checked in
  the same transaction as the write it guards. `stream.batch` appends in atomic
  or per-member modes.

- A new optional `telemetry` pack (`KHIVE_PACKS=kg,telemetry` or `--pack kg
  --pack telemetry`; not in the default set): an operator-declared `[telemetry]`
  channel table classifies event kinds onto a `durable` or `ephemeral` carrier
  with a `stop`/`gap` failure posture. `telemetry.emit` accepts a kind and an
  arbitrary JSON payload; `telemetry.read` counts and returns durable records;
  `telemetry.channels` reports the effective table.

- `gtd.repair(items=[{id, changes}], apply=false)`: an explicit, caller-reviewed
  way to correct a stored task's `created_at`, `updated_at` or `status` when it
  was written outside the lifecycle rules, defaulting to a dry run that returns
  the plan without writing.

- `gtd` task creation accepts an optional `timezone` (an IANA zone name) for
  anchoring a date-only `due` to a caller's own zone instead of the runtime's
  single configured display zone, and echoes the zone actually used back as
  `due_timezone` on every task carrying a `due`, including when the zone was
  defaulted rather than named explicitly.

- `gtd.tasks` accepts `tags`, `tag_mode` (`any`, the default, or `all`), and
  `context_entity_id` filters, applied before pagination and honored when
  computing the excluded-terminal-task hint.

- `comm.send` and `comm.reply` accept an optional caller key. A retried call
  with the same key and an unchanged payload returns the original message
  pair's ids, thread and timestamp with no new write, instead of creating a
  duplicate; a different payload under the same key is refused as a conflict.

- `comm.inbox` and `comm.thread` accept `mailbox_actor`. An owner can name
  trusted readers in a new `[actor] mailbox_readers` config, and a granted
  reader can inspect that owner's inbox or thread without changing caller
  identity, marking anything read, or gaining any right to reply.

- `comm.read` returns the message body (`subject`, `content`, `from`, `to`,
  `direction`, `created_at`) by default once the read mark succeeds, so reading
  a message no longer needs a follow-up `comm.thread` call. Pass `body=false`
  to keep the previous acknowledgement-only shape; `comm.mark_read` is
  unchanged in both modes.

- `knowledge.upsert_atoms` accepts `dry_run`: it runs every per-item input
  check, the secret-gate check, and the read-only-target checks the write path
  runs, over the whole batch, and returns a verdict per submitted item in
  submission order, without acquiring an atom writer or writing an atom row,
  index entry, or refusal event.

- `search` accepts `text_mode` (`all_terms`, the existing default, or
  `any_term`) for the lexical arm of KG entity and note search. KG search
  responses also carry `arm_participation`: per-arm (text and vector) evidence
  of whether each arm ran, was skipped, or errored, with bounded final
  candidate counts.

- A new admin capability moves records between namespaces, backed by a
  namespace schema census derived from the live composed registry rather than
  a fixed table list, so a migration that adds a namespace-bearing table is
  refused by name instead of being silently left unmoved by an older sweep.

- `kkernel entity-type-backfill --dry-run|--apply`: an admin subcommand that
  promotes an entity's legacy `properties.type` value into the `entity_type`
  column, classifying against the full composed runtime registry (the
  built-in table plus every loaded pack) rather than the built-in table alone.

- `schedule.remind` and `schedule.schedule` accept fixed intervals
  (`every:<N><s|m|h|d>`) and five-field cron expressions evaluated in UTC,
  alongside the existing `daily`/`weekly`/`monthly` aliases. One parser now
  serves both creation and the executor, so a stored repeat is always one the
  drain can advance; an impossible or malformed pattern is refused at
  creation rather than stored and silently never firing.

- `[gate].deny_writes_for`: actor-id patterns (`*` as the only wildcard)
  matched against it restrict a matching enrolled caller to explicitly
  reviewed read operations; writes and unclassified operation names fail
  closed for a matching actor.

- The daemon refuses to start a second `khived` instance on a socket a
  supervisor has already claimed, reading a marker file written beside the
  socket instead of losing the race to a client's on-demand spawn, which
  previously won by cadence and left the machine served by whichever process
  happened to call first.

- The `@khive-ai/cli` npm compatibility package is now published alongside the
  umbrella package on every release, with matching versions validated before
  publish.

### Changed

- KG and coordinated search publish `rank_score`, `rank_score_kind`, and retained
  component `signals`. The deprecated `score` field is an exact compatibility
  alias. `min_rank_score` applies an inclusive fixed-point floor before the final
  result limit, including time ordering; `min_score` remains a deprecated alias,
  and supplying both names is rejected. Agent presentation rounds the new score
  fields after filtering and omits an empty evidence object. Knowledge search
  and memory recall keep their existing scoring contracts.
- **Breaking**: runtime `SearchHit` and `NoteSearchHit` values now include
  `rank_score_kind` and typed `signals`. Struct constructors must identify the
  ordering strategy and explicitly retain available component scores; an absent
  signal uses `None`. `FusionExecutor` implementers must add
  `rank_score_kind()`, choosing `rrf`, `vector`, `keyword`, `weighted`, or `union`
  according to the executor's ordering strategy. The existing `score` field
  remains the canonical deterministic ordering value. Note search computes its
  salience weight with fixed-point arithmetic, so rounding at the smallest score
  increment can differ from the previous floating-point calculation.
- **Breaking**: the `web` pack no longer reads a `.well-known` application manifest or emits
  `machine_view`/`agent_tool`/`agent_skill` entities — see the `web.*` entries above and
  `docs/packs/web.md`.
- Standalone `stream.append` now consults the owning pack's `KindHook::prepare_create` before
  creating a caller-selected note kind, preserving pack-owned admission and field normalization.
  When the kind has a hook, an object record's fields are read as the create arguments the hook
  sees, so a pack normalizes or refuses the same input it would receive through `create`.
- `KHIVE_EMAIL_DEFAULT_ACTOR` now falls back to `local` when unset or blank,
  matching `KHIVE_EMAIL_INGEST_NAMESPACE` and the adjacent startup resolver,
  instead of a hard-coded identity with no meaning outside the deployment it
  was named for. Behaviour with the variable explicitly set is unchanged.
- Uncorrelated Telegram messages can be routed with
  `KHIVE_TELEGRAM_DEFAULT_ACTOR`; the unset or blank default remains the isolated
  `telegram:bot` inbox. Routing them to `local` requires an access policy that
  protects the local inbox from anonymous readers.
- **Breaking**: `gtd.complete` and `gtd.transition` to `done` now refuse with
  `reason=dependency_blocked` when the task's dependency edges are unresolved,
  naming each blocker, its state, and the count; a cancelled or missing
  blocker refuses on the same grounds, because neither establishes that the
  depended-on work happened. Cancelling a blocked task, and every non-terminal
  move, stays legal. Pass `ignore_dependencies=true` on either verb to keep
  the previous always-succeeds behavior.
- `memory.prune` accepts `min_effective_salience`, selecting on the same
  decay-adjusted salience value `memory.recall` already ranks with, instead of
  only the raw stored `salience` column. A memory whose effective salience has
  decayed near zero can now be selected for pruning even though its stored
  `salience` alone would not clear a `min_salience` floor; `min_salience` is
  unchanged and the two selectors union rather than replace one another.
- `active` and `waiting` tasks can move directly to `someday` instead of first
  requiring an intermediate `next` transition.
- `gtd.tasks`'s default listing now excludes a task whose stored status is not
  one of the canonical open states, the same way it already excluded terminal
  ones, instead of listing an unrecognized legacy status as open work; the
  empty-result hint gains `unrecognized_status` alongside `done` and
  `cancelled`.
- `brain.create_profile`'s `seed_priors` now rejects an unrecognized top-level
  key (for example a `relevance` shape the handler never read) with
  `InvalidInput` naming the key, before any profile is written, instead of
  silently ignoring it and creating the profile anyway.

### Fixed

- The events daemon no longer releases SQLite's advisory locks on its own
  database. Permission hardening of the `-wal`/`-shm` sidecars ran after the
  database was opened and closed a descriptor on each file, which under POSIX
  drops every lock the process holds on that inode; a backup or inspection
  connection closing afterwards then took itself for the last connection,
  checkpointed, and unlinked the sidecars while the daemon kept writing to the
  unlinked files. Hardening now runs before the open, the post-open check uses
  `lstat` only, and a cross-process test asserts the locks are held.
- The email channel stopped receiving mail for up to about an hour after the
  host woke from sleep: its OAuth token cache measured freshness on a
  monotonic clock that does not advance while the system sleeps, so a token
  fetched before sleeping read as fresh long after it had actually expired in
  wall time. The cache now checks both the monotonic and wall-clock deadline,
  and a token the server rejects is invalidated immediately so the next poll
  fetches a replacement.
- Inbound IMAP fetches are now capped per message
  (`KHIVE_EMAIL_IMAP_MAX_MESSAGE_BYTES`, default 25 MiB) and per page
  (`KHIVE_EMAIL_IMAP_MAX_PAGE_BYTES`, default 50 MiB); a message over the
  per-message cap is quarantined without its body instead of stalling the
  poll or exhausting memory, and later messages on the same page still
  ingest.
- The Telegram channel now honors a 429 response's `retry_after` interval,
  pausing outbound sending for that interval, instead of retrying a
  rate-limited channel at its normal cadence.
- A cron expression that can never occur on any real calendar date (for
  example `0 9 30 2 *`, February 30th) is now refused when a schedule is
  created, instead of being accepted and stored without ever firing.
- Daily and weekly schedule recurrence no longer panics when the next
  occurrence would fall outside the representable date range; it reports
  that no successor exists instead.
- A remote git URL with an `@` inside a path segment (for example
  `https://evil.example/x@github.com/org/repo`) no longer has its real host
  silently dropped when the git pack derives a GitHub `owner/repo` slug for
  policy checks.

- Knowledge-graph sync now refuses an entity carrying the reserved
  `khive:secret_gate` property before it can replace the database, stores an
  entity kind given as an alias or case variant under its canonical name, and
  hashes a symmetric edge (`competes_with`, `composed_with`) the same way in
  either endpoint order, so status no longer reports a change right after a
  clean sync.
- `neighbors` and `traverse` resolve a full-id anchor or root by id, the same
  way `get` does. An absent anchor or root is now a not-found error, naming the
  missing root for `traverse`, instead of an empty result; the edges and
  neighbor records returned stay scoped to the caller's visible namespaces.
- Remote issue and pull-request ingest no longer blocks a runtime worker on a
  slow or hung `gh` call: the probe and page fetches run as async child
  processes with a 60-second deadline and bounded output, and a failed page
  reports its typed reason (timeout, output limit, missing program). Moodboard
  raster decode, resize and encode run off the async workers.
- Pack schema ownership recognizes a table however its DDL spells the name
  (quoted, bracketed, `main.`-qualified, `TEMP`, or behind a comment), and
  every pack's tables are claimed before any DDL runs, so a collision between
  two packs fails boot by name with nothing applied. A repeated named-vector
  lookup reuses the verified store instead of re-scanning the vector table and
  taking the writer on every call.
- Brain profile accounting: the dispatch hook no longer holds a namespace lock
  across unrelated requests, and pending signals are bounded (drops are counted
  in `brain.state`). Feedback that names a served row must match that row's
  namespace, target and accounting profile. An archived profile no longer
  accumulates automatic updates, an explicit recall naming an archived profile
  is refused, and the default profile can no longer be deactivated or archived.

### Security

- Staged upload filesystem operations are race-free on Unix and are not on other
  platforms. The Unix paths open relative to a retained root descriptor and
  refuse to follow symlinks; the non-Unix paths validate and then resolve the
  same path again, so a local process able to write inside the blob root can
  substitute a directory, junction or reparse point in that window. The trust
  boundary is stated accordingly: the blob root, its contents and its ancestors
  must be writable only by trusted processes, including processes under the same
  account. A handle-based replacement is follow-up work and needs native coverage
  on the affected platform before it can be believed.
- `rustls` bumped to 0.23.45 for RUSTSEC-2026-0285: a TLS 1.3 handshake
  message could be accepted across an encryption level boundary in 0.23.42
  and earlier.
- The web pack's pinned egress HTTP client no longer picks up a proxy from
  the process environment or system configuration, and IPv4-mapped, NAT64,
  and 6to4 IPv6 address forms carrying a private or loopback IPv4 destination
  are now classified and refused instead of being read as ordinary public
  addresses.
- **Breaking**: the Telegram channel now accepts an inbound message only when
  both the chat id and the sender id match. A deployment whose configured
  chat is a group must set `KHIVE_TELEGRAM_AUTHORIZED_SENDER_ID`, or the
  channel refuses to start; previously a group chat needed no such setting,
  and a message from any member of that group was accepted and attributed to
  the maintainer.
- Secret-detection gate hardening across the release: a PEM private key is
  now matched by its body under the header rather than the header alone,
  lookup-key labels match whole rather than by suffix, masking is scoped to
  inline credential values, and a technical reference (a path or a hash)
  beside a credential word no longer triggers a false refusal.
- A generic `create` or update of a `message` note now refuses a
  caller-supplied `external_id`. The value is set only by inbound ingest and
  by the outbound delivery claim, so a caller can no longer choose an
  outgoing `Message-ID` or steer reply threading into another conversation.

## [0.8.0] - 2026-08-27

### Added

- Dedicated events daemon: the events plane is split from the main request path
  onto its own versioned transport, with independent routing and configuration
  (ADR-170).
- Content-addressed attachments: a new `attachments` table with durable claim
  fences and a phase-gated garbage collector that refuses to delete blobs still
  referenced by an active sweep (ADR-121, ADR-160).
- `BlobStore::get_bounded_verified` — blob reads that are both size-bounded and
  digest-verified on the read path (ADR-160 phase 1).
- `comm.inbox` bounded long-polling via `wait_ms`, `since`/`before` time-window
  filters, sender and recipient filters (`from_actor`, `from_prefix`,
  `exclude_from_actor`, `to_actor`), `subject_contains`/`content_contains`
  matching, projection via `fields`, and projected sent-message history via
  `box="sent"`.
- `comm.mark_read(ids=[...], atomic=false)` as the canonical bulk mark-read
  surface, with an opt-in all-or-nothing transaction and the released
  `comm.read(id|ids)` forms retained for compatibility. This closes #1387's
  residual scope after #1572 shipped best-effort bulk read marking and ADR-057
  superseded its original namespace/legacy-recipient assumptions (#1387).
- Deterministic GQL `SKIP` paging with structured `has_more`/`next_offset`
  continuation metadata for result sets beyond the query page bound (#1601).
- Semantic review workbench with a dedicated review contract, `khive.review.v1`
  (ADR-145).
- Service provenance and kind classification for entities (ADR-167),
  `person`→`org` and `org`→`org` edge pairs, and entity-tag filtering.
- Recall pipeline: `created_after`/`created_before` windows, multi-model vector
  fusion, a weighted feature-combination reranker on the main recall path,
  exposed `top_k`/`fusion_strategy`/`score_floor` knobs, and an
  `IdentityReranker` plus cross-encoder re-export seam.
- Dual embedding model registry, MiniLM alongside paraphrase (ADR-043), an ANN
  consumer-pending write log with a model-sequence index, and the
  `KHIVE_ANN_FRESH_TAIL` knob.
- Code pack L2 symbol-tier scanner and call-graph ingest, preserving ingest
  provenance and coverage.
- Remaining request-surface parameter additions, each optional:
  `brain.auto_feedback(target_id)`, the exact full UUID or compact id of the one
  result being judged, required when `signal` is supplied and required to occur
  exactly once in `results`; `search(source)`, filtering by exact retrieval
  source (`text` | `vector` | `both`) inside a bounded candidate window before
  the caller limit, where `both` means the hit received text and vector
  contributions; `list(session_id, observed, selected)` for `kind="event"`,
  filtering events by exact full session UUID and by events that observed or
  selected every listed exact full UUID, with short-prefix resolution rejected
  because it can miss or be ambiguous; `comm.thread(fields)`, the message-field
  projection already shared with `comm.inbox`, rejecting unknown fields;
  `code.ingest(tiers)`, selecting any of `l1` | `l1.5` | `l2`; and
  `update(entity_type)`, setting a registered entity type validated against the
  entity kind's closed vocabulary and reindexed.
- A precisely specified, supervisor-readable daemon exit-code contract (ADR-049
  Amendments 4-7). This contract is new rather than changed: v0.7.0 carried no
  exit-code table, no emitted set and no reserved set.
- Writer and storage observability: an append-only writer-timeout event sink
  with a liveness heartbeat, slow writer-stage timing sinks that record queued-
  write latency rather than only failures, and writer-contention plus
  WAL/checkpoint diagnostics.
- Recoverable `git.digest` receipts.
- Moodboard pack: visual-asset ingest and exact descriptor-space retrieval
  (ADR-148), plus actor-scoped calibrated pairwise preference learning
  (ADR-149) — actor-attributed randomized serve and judgment events,
  deterministic grouped logistic BCE training, temperature and tie calibration,
  and `lattice-fann` model serialization and inference. The pack registers seven
  verbs: `moodboard.ingest`, `.search`, `.serve`, `.judge`, `.preference`,
  `.train_preference`, `.model`. It is not in the default pack set and must be
  selected explicitly via `KHIVE_PACKS` or `--pack`.

### Changed

- `resolve_project_actor_id` (khive-runtime) now returns
  `ConfigError::ExplicitConfigMissing` when the explicit
  `--config`/`KHIVE_CONFIG` path does not exist, instead of resolving to
  `None` and falling through to discovery. This matches the explicit-tier
  contract of the database-anchored config loader (ADR-035).
- Daemon recovery is gated and fail-closed, and hung SQLite reads are now
  interrupted rather than blocking indefinitely.
- `query` takes `page_size` for the result-page bound, with a minimum of 1, a
  default of 500 and a hard cap of 10 000. The former `limit` is retained as a
  deprecated alias and is mutually exclusive with `page_size`; a `LIMIT` in the
  query text composes as the smaller of the two bounds.
- Schema migrations advance from V16 to V20, plus a coordinated V21 attachments
  cutover. V21 is deliberately not an ordinary versioned migration: it is
  applied through a coordinated path (`ATTACHMENT_CUTOVER_VERSION = 21`), so a
  database at V20 records V21 only once that cutover completes.

### Breaking (Rust crates)

Source-breaking for callers of the published crates. Neither is on a wire
format, so MCP clients are unaffected; only code compiling against
`khive-storage`/`khive-types` needs to change.

The version number carries this signal on purpose: under Cargo's semver rules a
`0.x` minor bump is the breaking bump for `0.x` crates, so `0.7 → 0.8` is what a
dependent's resolver reads as incompatible.

- `BlobStore::get` — removed, superseded by `BlobStore::get_bounded_verified`,
  which bounds the read and verifies the digest on the read path. Callers move
  to the new method; there is no deprecated shim.
- `Entity::with_content_ref` — removed builder method. The public `content_ref`
  field itself remains, so construction through the field is unaffected.

### Removed

An on-disk schema change, listed separately from the API breaks above because it
is a different kind of removal with a different consequence.

- The legacy `entities.content_ref` column, retired by the V21 attachments
  cutover. This one is on-disk rather than an API change, and readers are
  unaffected: `content_ref` was already computed as a subquery over the
  `attachments` table before V21 ran, so consumers were being served from the
  new table already. What it does change is rollback — see the migration note
  below.

### Migration note — V21 is forward-only

A database that has run V21 cannot be served by a v0.7.0 binary. Pin `v0.7.0`
before upgrading if you need to roll back.

V21 does not discard data it cannot account for. The drop is issued inside the
coordinated cutover transaction and only after a universal validation pass: any
entity carrying a `content_ref` without an exactly-matching attachment row
aborts the migration with an `InvalidData` error. The migration refuses rather
than dropping.

## [0.7.0] - 2026-08-02

This release was tagged without a changelog entry. The entry below records the
one item that was pending in `[Unreleased]` at the tag; for the full contents
see the `v0.6.0...v0.7.0` comparison.

### Added

- `whoami` verb (kg pack, bare name): reports the caller's actor reference,
  write namespace, and read-visible namespace set already resolved by the
  runtime for the current request.

## [0.5.0] - 2026-07-13

### Added

- BlobStore content-addressed blob capability (ADR-111, #922).
- GQL WHERE operators `CONTAINS`, `STARTS WITH`, `IN`, `IS NOT NULL` (#892).
- ADR-104 Stage C entity-anchored recall candidate extraction (#881).
- `resource.cost_unit` emission on runtime operations (ADR-103 Amendment 1, #927).
- Atomic proposal create plans in `khive-runtime` (#904, #928).
- Pack-declared entity-type subtype composition at boot (ADR-017, #925).
- Vamana ADR-110 Layer A feature-gated parallelism with deterministic serial fallback (#896).
- Request correlation id threaded across daemon frames and audit events (#948, #951).
- Slow-request and timeout logging for `knowledge` pack compose (#915).

### Changed

- Daemon strict mode now fails a request on fallback instead of degrading silently (#947, #949).
- Publish pipeline uses topological crate order with path-only cyclic dev-deps (#901).
- `lattice-embed` and `lattice-fann` dependencies bumped to 0.6.0 (#885).

### Fixed

- `gtd` preserves RFC 3339 due-date fidelity in agent-mode presentation (#956).
- `brain.event_counts` normalizes the actor filter and adds `counts_by_verb` (#943, #944).
- `pack-kg` exposes effective list limits (#894, #930).
- `memory.recall` emits `recall_executed` events (#866, #929).
- FTS5 metacharacters sanitized in `khive-db` query construction (#916, #932).
- Fired schedule reminders deliver to the creating actor's inbox (#897).
- ADR-091 Plank 1 background age sweep over `tx_registry` (#921).
- `memory.recall` bounded by a fail-soft deadline (#919).
- `pack-comm` health and probe honor the injected namespace (#914).
- `pack-schedule` preserves the ISO timezone offset in remind create-response rendering (#911).
- `pack-kg` create help schema includes the `resource` entity kind (#909).
- `pack-git` masking applied uniformly to all external-origin ingest fields (#910).
- Secret gate uses token-boundary trigger matching to stop path-slug false positives (#888).
- Batched `neighbors` results keyed by the requested node (#891).

## [0.4.0] - 2026-07-12

Published to crates.io on 2026-07-12; backfilled here as the tag and changelog entry did
not accompany that publish.

### Added

- Workspace entity kind with `contains` edges to git/gtd/session notes (#873, #874).
- `khive-pack-code` v0 admin-only code-ingest path (ADR-085 Amendment 3, #848).
- Daemon-resident schedule drain tick with missed-event policy (#782).
- `resolve_reference` capability and recently-referenced ring (#762).
- `git.digest` paged ingest with URL clone cache (ADR-088 Amendment 1, #761).
- ADR-104 Stage A/B serve-time profile projection and bounded per-entity posterior term in
  recall scoring (#743, #745).
- Auto-extraction of `entity_names` from the recall query when the caller omits them (#738).
- `brain.event_counts` windowed event-counts read verb (ADR-103 Stage 1, #737).
- Daemon audit `duration_us` and phase telemetry, plus `comm.health` resource self-report
  (ADR-103 Stage 1, #732).
- MCP bridge protocol mismatch self-heal via in-place re-exec (#731).
- `khive-changeset` op-list model and NDJSON-delta codec (ADR-101, #715), with envelope
  `batch_id` and field-scoped update preimage (#725) and a `kg commit` tier-2 primitive (#721).
- Five configurable rule classes for `kg validate` (#712).
- Lifecycle events, checkpoint pressure telemetry, severity ladder, and link-verb audit
  enrichment (#703).
- `khive-pack-git` v0: commit/issue/PR ingestion with provenance edges (ADR-088, #692).
- Store backup tooling (ADR-100, #677) with per-job retention knobs (#684).
- ADR-099 atomic CLI surface for `kkernel exec --ops-file` (B1-B3, #678, #680).
- Single-writer `WriterTask` core with a bounded write queue; all write paths route through it
  (ADR-067 Component A, #670).
- Per-request identity served over one warm daemon registry (ADR-096 Fork 1, #660).
- Read-only `comm.health()` verb with daemon-persisted heartbeat rows (#615).
- ADR-091 Plank 0/2: open-transaction registry, WAL checkpoint instrumentation, and WAL
  TRUNCATE escalation with rate-limited guards (#591, #593).
- `context` verb: entity-anchored graph context in one call (ADR-089, #588).
- Recall serve-time attribution wired into the serve ledger (ADR-081 §5, #583).
- ADR-081 retune-driver substrate: implicit weight, bounded-mass fold gate, serve ledger (#497).
- `khive-pack-session` T1 verb surface (store/list/resume/export) and a ChatGPT export mirror
  source (#411, #525).

### Changed

- `khive-runtime`, `khive-db`, and `kkernel` share canonical/atomic decision-step and DML code
  paths across the ADR-099 B3 series, closing duplication between the two execution modes.
- `begin_tx` retired; session ingest routes through `atomic_unit` (ADR-099 D5, #673).
- Edge-relation error hints now derive from installed pack `EDGE_RULES` (#621).

### Fixed

- FTS5 metacharacters sanitized in recall/search query construction (#880).
- Malformed-policy output masked from Gate deny reasons and audit logs (#853).
- Typed validation errors instead of panics on invalid `khive-quant` train/encode shapes (#854).
- `resource` entity kind accepted in JSON/NDJSON import adapters (#856).
- Every published crate declares `rust-version` (MSRV 1.91.0) (#855).
- Bounded ANN wait in `memory.recall` with lexical fallback (#859).
- Exact-name entity lookup checked before hybrid fallback in `resolve` (#852).
- Substrate node labels (`entity`/`note`) made satisfiable in GQL/SPARQL (#857).
- `pack-git` scratch-cache ENOENT race closed on the macOS flake family (#847).
- `link()`/`link_many()` guarded against concurrent hard-delete (#826).
- LIKE wildcards escaped in entity name-prefix resolution and Vamana snapshot invalidation
  (#834, #824).
- `FeedbackExplicit` signal observation decoded from `target_id` (#831).
- Credentials masked in `pack-git` issue titles and PR notes without dropping content
  (#835, #785).
- Daemon confirms a dead process before killing it, closing a recovery race (#838).
- `comm.probe` cursor made commit-order safe (#827).
- DSL container-nesting depth and input length bounded (#823).
- `gtd` next/tasks push status/assignee/priority filters into SQL (#825).
- Unreachable strong-count checkpoint exit replaced with a watch signal (#822).
- Stale ANN served during rebuild so the recall request path is not blocked (#812).
- Compact hex prefixes normalized before LIKE-scanning hyphenated ids (#816).
- Generation-check on ANN install closes a stale-build race (#815).
- `ensure_clone` refuses unowned cache-key directories (#788).
- IMAP UID cursor progress persisted for the email channel (#784).
- GQL result truncation warns at the 500-row cap (#802).
- Punctuated identifiers split correctly in FTS5 query sanitization (#790).
- RFC 3339 timezone offsets honored in relative-time display (#800).
- OAuth token refresh bounded by a timeout under the cache lock (#787).
- Over-cap commit embeddings truncated in `pack-git` (#789).
- Comm/GTD backlog burn: inbox sender filters, thread cursor pagination, message tags (#757).
- `brain.resolve` defaults the actor from the caller's dispatch identity (#742).
- Exactly-once forwarding, stale-daemon recovery, and cold-boot FTS guard in the daemon (#698).
- Tier-2 actor+namespace bindings resolved on the `brain` feedback path (#699).
- Multi-backend `annotates`→edge resolution, tier-3 config anchor, curation merge SQL
  unification (#695).
- Silent local-dispatch fallback eliminated; config_id topology parity with graduated
  fail-loud behavior (#698).

### Performance

- Shared MCP measurement client for the benchmark program (#865).
- Flagship coverage manifest and validator for benchmark tracking (#862).
- Throwaway readiness socket dropped and unknown-verb listing cached (#647).
- Neighbor queries for `direction=both` halved via a single `UNION ALL` expansion (#648).

## [0.3.0] - 2026-07-01

### Added

- Email channel transport (ADR-056): SMTP/IMAP adapter, app-only OAuth2
  (XOAUTH2) authentication, an outbound delivery loop with `Message-ID` and
  reply-to-actor routing, and an inbound round-trip (greeting, maintainer
  match, reply correlation).
- Session pack `khive-pack-session` (ADR-080): OSS session storage with a live
  daemon mirror of Claude Code sessions and Codex CLI transcript mirroring.
- Brain router seam: feature-gated lattice-fann router (M1), a
  `brain.register_adapter` integrity verb, `build_context_vector` reading live
  posteriors, and `router_state`/`adapter_set` snapshot persistence.
- ANN persistence (ADR-079): persist and warm-load v2 ANN segments so the
  daemon warm window is bounded by load cost rather than a full rebuild; ANN
  warming degrades to FTS-only instead of erroring.
- Output-format axis (ADR-078): `OutputFormat` (`json` / `auto` / `table`) with
  shape-aware rendering, orthogonal to presentation mode.
- Batch `create_many` for bulk entity creation; optional `entity_type` on
  `neighbors` and properties on `traverse`; property/tag filters on note search.
- Pack core-backend accessor (ADR-073) and a `SubstrateCoordinator`
  cross-backend link with federated search (ADR-029 Phase 2).

### Changed

- `kkernel exec` now defaults to `Verbose` presentation per ADR-045 §2 (the
  scripted / operator surface); the MCP `request` tool keeps the `Agent`
  default.
- Subhandler verbs are gated by wire origin rather than globally.
- Traverse performance: a recursive-CTE join-order fix yields a large speedup,
  and graph-traversal queries are batched to remove N+1 lookups.
- Namespace model (ADR-007 Rev 6): attribution-only namespaces, a per-actor
  episodic memory carve-out, and namespace-blind by-ID storage.
- Bumped `lattice-embed` to 0.4.2 and `lattice-fann` to 0.4.2.

### Fixed

- `knowledge`: `compose` reads resolved section posteriors; recall never
  returns a silent empty result while the ANN index is warming; a poisoned
  warming mutex is recovered instead of aborting the server.
- `retrieval`: property/tag predicates are pushed below result truncation.
- `runtime`: char-boundary-safe secret gate (no UTF-8/CJK panic); the
  configured actor is threaded into the gate request.
- `comm`: actor-addressed delivery (ADR-057) fixes cross-actor messaging; an
  anonymous inbox read leak is closed.
- `mcp`: the embedding-env warning fires only when a `[[engines]]` block
  overrides the `KHIVE_EMBEDDING_MODEL` / `KHIVE_ADDITIONAL_EMBEDDING_MODELS`
  pair, not when that pair is the applied fallback.
- Storage hardening: WAL-checkpoint discipline, BM25 poisoned-lock recovery,
  and `expires_at` honored in recall with `memory.prune` / `memory.vacuum`.

### Docs

- Per-crate READMEs, a crate-README template, and a full configuration
  reference.
- Stale `kkernel call` references replaced with `kkernel exec`.
- New and updated ADRs: 067/068 (cloud topology), 069/072 (Subject model), 073,
  074, 075, 076 (relation-set calculability), 078, 079, and 080.

## [0.2.11] - 2026-06-13

### Fixed

- Cross-platform compile: `DaemonRequestFrame` and `compute_config_id` imports
  in `kkernel/src/exec.rs` gated with `#[cfg(unix)]` to match their declaration
  in `khive-runtime`

## [0.2.10] - 2026-06-13

Full crates.io publish (all 29 workspace crates).

### Fixed

- `khive-brain-core` added to publish dependency order — unblocks
  `khive-pack-brain` on crates.io
- All inter-crate version references bumped consistently

## [0.2.9] - 2026-06-11

GitHub release only — crates.io remains at 0.2.8.

### Added

- Write-time secret detection gate — credential plaintext is hard-blocked from
  content-bearing verbs with a masked reason (#76, #83)
- Type-differentiated salience + decay defaults for memory writes: episodic
  0.3/0.02, semantic 0.5/0.005 (#70, #84)
- `knowledge.get` `include_sections` param (#89); draft atoms excluded from
  knowledge search by default with `include_drafts` opt-in (#78, #90)
- `brain_profile` config knob with 3-tier feedback resolution: explicit →
  namespace-bound → global (#52, ADR-035)
- Vendored JSON/JSONL data-leak pre-commit + CI check (#61)
- Reindex progress bars and domain mirror backfill (#19)

### Fixed

- FTS coverage gap: reindex now backfills pre-existing notes (#88) and entities
  (#96) into FTS; new canonical `entity_fts_document` constructor shared by all
  entity FTS write paths
- Embed-intent prefixes wired across all call sites — instruction-tuned
  embedding models receive `query:`/`passage:` correctly (#95)
- Hard delete purges soft-deleted records (#82)
- `kkernel kg validate` enforces closed-taxonomy schema checks (#41)
- khive-merge compiles again and is hardened (#21, #42)
- `kkernel exec` routes through the warm daemon when available (#63, #64);
  ANN warm removed from stdio — daemon owns hot state (#20)
- Nondeterministic HashMap ordering + startup robustness (#45)
- FTS UPDATE triggers narrowed to indexed columns — stops WAL bloat from
  embedding updates (#19)

### Security

- serde boundaries reject non-finite/NaN and invalid values (#49)
- gate-rego: entrypoint trimmed and validated to avoid latent fail-open (#43);
  tracing dependency restored (#66)
- Remote URLs redacted from git clone error messages (#40)
- brain `section_signals` validated; replay rows quarantined (#46)

### Changed

- Schema DDL moved from inline Rust strings to `.sql` files per ADR-015 (#51)
- Workspace dependency discipline; unused deps removed; `#[allow]` REASON form (#53)
- Oversized production files split; long functions extracted (#35, #56)
- Crate-doc shape + rustdoc hygiene pass (#36, #55)
- ADR freshness pass: ADR-019/023/024/030/051 (#48)

## [0.2.0] - 2026-05-22

### Added

- **kkernel binary** — new Rust admin/management CLI (ADR-076). Subcommands:
  `kkernel sync` (build real SQLite DB from NDJSON), `kkernel pack list`,
  `kkernel pack handler <name>` (pack introspection)
- **81-issue sweep** — resolved 77 issues across 12 parallel plays via `/show`
- ADR-065 through ADR-077 (13 new ADRs covering plugin intent routing,
  cross-plugin workflows, marketplace adaptation, note merge, batch conflict
  detection, bulk link creation, remote entity resolution, sync content-hash
  verification, communication/schedule packs, KG swarm self-correction,
  agent-driven PR workflow, kernel/MCP split, binary packaging strategy)
- DispatchHook trait for brain event emission (issue #158)
- PackTunable for MemoryPack with 3 tunable parameters (#159)
- entity_kind and note_kind in search response (#160)
- Properties filter for search verb (#163)
- Neighbor/traverse enrichment with entity name + kind (#162)
- Memory plugin, GTD plan/process skills, KG agent improvements
- CHANGELOG.md, CONTRIBUTING.md, SECURITY.md
- 25+ regression tests across the audit-correction round
- Deno CLI: kg diff, kg log, kg stats, kg doctor commands

### Changed

- **neighbors/traverse response**: `node_id` → `id` on the JSON wire (#148).
  Internal Rust still uses `.node_id`. Legacy `node_id` accepted as input alias.
- FTS5 score normalization: linear rescaling within result set (0.05, 1.0]
  replaces the collapsed `1/(1+|rank|)` formula (#149)
- VCS crate restructured: superseded modules removed per ADR-048, foundational
  primitives (hash, types, error) retained
- CI script runs Deno tests from `cli/` directory (fixes import map resolution)
- Clippy enforced with `--all-targets` (catches test-only dead code)
- `khive kg sync` now shells out to `kkernel sync` for real SQLite DB build
  (replaces the dishonest JSON-as-DB stub)

### Fixed

- Flaky tracing test: global subscriber + unique gate_impl name filter (#161)
- MemoryPack::active_config was dead code — tuning had no effect (#159)
- Pagination offset hardcoded to 0 for entity/note list (#145)
- Contract tests: query row wrapping + field rename handling (#138)
- annotates edge source-must-be-note constraint documented in ADR-002 (#146)

## [0.1.4] - 2026-05-20

### Added

- Brain pack with event-driven auto-tuning (ADR-064)
- Configurable recall pipeline (ADR-062)
- Retrieval objectives for vector, text, and graph proximity scoring (ADR-061)
- Bayesian fold extensions: precision tracking and epistemic weight (ADR-059)
- Fold cognitive primitives crate (ADR-058)
- Dynamic pack loading with inventory-based self-registration (ADR-063)

### Changed

- Pack system now uses inventory-based self-registration; packs declare themselves
  at compile time and are discovered at runtime without manual wiring

## [0.1.2] - 2026-05-17

Maintenance release. Pack architecture documentation updates and workspace version alignment.

## [0.1.1] - 2026-05-16

Maintenance release.

## [0.1.0] - 2026-05-16

### Added

- Initial release
- Core crates: `khive-types`, `khive-score`, `khive-storage`, `khive-db`,
  `khive-query`, `khive-runtime`, `khive-request`
- Pack system with built-in packs: `kg`, `gtd`, `memory`
- MCP server (`khive-mcp`) exposing a single `request` tool that dispatches
  verbs through the loaded pack registry
- Deno CLI for git-native knowledge-graph operations
- Marketplace plugins for KG and GTD workflows

[Unreleased]: https://github.com/ohdearquant/khive/compare/v0.3.0...HEAD
[0.3.0]: https://github.com/ohdearquant/khive/compare/v0.2.11...v0.3.0
[0.2.0]: https://github.com/ohdearquant/khive/compare/v0.1.4...v0.2.0
[0.1.4]: https://github.com/ohdearquant/khive/compare/v0.1.2...v0.1.4
[0.1.2]: https://github.com/ohdearquant/khive/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/ohdearquant/khive/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/ohdearquant/khive/releases/tag/v0.1.0
