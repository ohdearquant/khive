# Read parameter declaration guard

The `gate_operation_census` test pins the declared parameter names, type hints and
required flags of every registered operation classified as `Read`. The baseline
in `tests/fixtures/read-parameter-signatures.json` contains 129 handlers and 556
parameters at domain-effects-v63. The first review used the literal `HandlerDef`
and `ParamDef` declarations at `a4d5ca7b3715cdf7f0bcb4f7dae0e4acc92e00c1` and
`08293b5f52f81a37da94310938a5abac4c3d5467`. Later additions are recorded
below. Shared constants and constant parameter
constructors are expanded from their definitions. No handler was dispatched to
produce this baseline.

The guard complements the existing exact-name classification census. It covers
public verbs and internal handlers, including the read-classified assertives that
read-only admission already excludes. `authorize.visible` is a Runtime policy
pseudo-operation without a handler declaration and is excluded. Optional packs
remain in the baseline; each linked optional pack is checked when its feature is
enabled. The classifier-wide baseline check catches a new read name even when
that pack is not linked in the current build.

A changed declaration fails with the affected handler names. Before updating its
entry, inspect the parameter's handler branches and helpers for writes. Record the
finding and any necessary classification or admission change with that source
change. Do not refresh the entire baseline merely to make the test pass. Parameter
order and prose-only description changes do not affect this comparison.

## Semantic review remains incomplete

This guard is a declaration baseline, not certification that every existing
parameter is write-free. Issue [#7059](https://github.com/ohdearquant/khive/issues/7059)
still requires the complete parameter-effect audit and any resulting fixes.
Changes to behavior behind an unchanged declaration, nested object members, and
undeclared compatibility arguments are outside this guard. Those still require
source review.

The bounded source checks accompanying the baseline established the following
specific observations at the pinned revision:

| Handler           | Parameters checked                           | Source observation                                                                                                                        |
| ----------------- | -------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------- |
| `session.resume`  | `id`                                         | `handlers/resume.rs::handle_resume` fetches the session through the core store and renders it.                                            |
| `session.export`  | `id`, `format`                               | `handlers/export.rs::handle_export` fetches and serializes the record; it does not write a file.                                          |
| `brain.config`    | `parameter`                                  | `handlers/brain_handlers.rs::handle_config` selects a posterior from locked state and renders it.                                         |
| `brain.resolve`   | `actor`, `namespace`, `consumer_kind`        | `handlers/brain_handlers.rs::handle_resolve` reads binding resolution; these parameters do not create a profile or binding.               |
| `knowledge.fold`  | all six declared parameters                  | `knowledge/fold_handler.rs::fold` validates and computes a greedy selection without using its Runtime or token.                           |
| `tool.list`       | `include_decision` and its dependent `actor` | `handlers.rs::list_rows` calls `policy::decide`, which reads policy and grant rows; it does not call the receipt-writing decision helper. |
| `charter.compile` | `source`, `domain`                           | `pack.rs::compile` reads the registry and computes a definition; publication is a separate handler.                                       |
| `comm.probe`      | `actor`, `since_us`, `stale_minutes`         | `handlers/probe_cursor.rs::handle_probe` validates the mailbox view and reads its bounded page and count; it does not mark messages read. |

Each source path above is within the correspondingly named pack crate. These
observations do not extend to every transitive initialization or audit effect.

The existing `Read` contract permits incidental audit, cache and maintenance
effects; it is not a physical read-only guarantee. This change does not alter that
contract, the side-effecting assertive exclusions, or either entry point's
`save_to` refusal. See
[`operation-access.md`](../../khive-gate/docs/api/operation-access.md),
`VerbRegistry::is_reviewed_read_only_operation` and
`VerbRegistry::SIDE_EFFECTING_ASSERTIVE_VERBS` in Runtime's `pack/catalog.rs`.

## Declarations added after the first baseline

Seven declarations changed between the two revisions above. Each new parameter was
read in its handler before its entry was added:

- `git.is_ancestor` (`repo`, `base`, `head`): `local_handlers.rs::handle_is_ancestor`
  resolves both selectors to commits and runs `git merge-base --is-ancestor`. It takes
  no credential and moves no ref.
- `git.issue_list` `label` and `git.pr_list` `head`: `listing.rs::requested_label` and
  `requested_head` validate one value that narrows the platform listing request.
- `git.log` `body`: `local_git_log.rs` decides whether the message body already read
  through `git cat-file --batch` is returned.
- `memory.recall` `exclude_ids`: `handlers/common.rs::excluded_ids` parses full UUIDs
  into a set, and `handlers/recall.rs` drops those ids from the candidate list.
- `memory.supersede_census` `cursor`: `handlers/supersede_census.rs` passes it to
  `MemoryCensusScope::page`, which reads one page of findings.
- `search` `rerank`: `coordinator/rerank.rs` in kkernel and `handlers/search_rerank.rs`
  in the kg pack rescore the fused candidates by embedding cosine inside
  `await_request_read_phase`.

One declaration changed after the second revision:

- `forms.neighbourhood` `nodes`, with `node` no longer required: `handlers/read.rs::neighbourhood`
  loads the forms graph once and answers each listed name with the reply or refusal a call naming
  it as `node` gives. It writes nothing.

Two read handlers were added after it:

- `operation.trace` (`operation`, `voided`) and `operation.traces` (`goal`, `document_type`,
  `act_type`, `typed`, `voided`): `pack_trace.rs` reads the operations and records the caller
  reads and computes each trace in memory. `voided` chooses whether sent-back records stay in the
  trace. Neither writes.

The git, memory, kg, forms and operation paths are within the correspondingly named pack crates.

Two more read handlers followed:

- `operation.get` (`id`) and `operation.list` (`goal`, `opened_from`, `opened_to`, `typed`,
  `identity`, `trace`, `voided`, `page`): `pack_list.rs` reads operation rows and their goal and
  observation records in the namespaces the caller reads, and with `trace` traces each candidate as
  `operation.trace` does. `page` bounds the rows read and names where the next page starts. Neither
  writes.

One more read handler followed:

- `operation.contract` (`type`, `version`, `type_namespace`, `proposal`): `pack_approval.rs::contract`
  reads a published version, or the candidate of a version 1 proposal from the kg change set, and
  the approval rows of one namespace through the SQL reader. `type_namespace` narrows where the type
  is looked up and `proposal` chooses the candidate in place of a published version. It writes
  nothing; `operation.approve`, a write, is the handler that records approvals.

One more read handler followed:

- `operation.conform` (`operation`, `type`, `version`, `type_namespace`, `proposal`):
  `pack_conform.rs::conform` reads one operation's records through the SQL reader and the version it
  is read against: the one the operation pins, a published version as `operation.contract` reads it,
  or the candidate of a version 1 proposal from the kg change set. `type`, `version` and
  `type_namespace` name a published version and `proposal` names a candidate in its place. It writes
  nothing.

One more read handler followed:

- `operation.facts` (`operation`, `as_of`, `basis`): `pack_facts.rs::facts` reads one operation's
  records through the SQL reader and the type it pins, and folds the facts in memory as the
  frontier does. `as_of` and `basis` choose the records applied. It writes nothing.

Parameters were then added to read handlers:

- `operation.frontier` (`forms`): on an operation opened without a type,
  `pack_untyped.rs::frontier_untyped` adds the named forms to the roots it assesses. It reads the
  operation's records through the SQL reader and the forms pack through `forms.neighbourhood`,
  `forms.resolve`, `forms.subjects`, `forms.terms` and `forms.check`, each a read; the only
  `forms.load` calls in `pack_untyped.rs` and `pack_untyped_places.rs` are in their test modules. A
  typed operation refuses `forms`. It writes nothing.
- `forms.check` (`channel`): names the channel the forms are submitted through. The check resolves
  it against the channel term lists it already reads and evaluates channel premises with it. It
  writes nothing.
- `operation.conform` (`operations`): `pack_conform.rs::conform_population` reads each named
  operation as the one-operation read does, through the SQL reader, against the version named by
  `type` and `version` or by `proposal`, and returns departure counts only. `operation` is no
  longer required: a call gives it or `operations`. It writes nothing.
- `operation.contract` (`as_of`): for a published version, `pack_approval.rs::published_contract`
  reads the time at which `in_force` is given, the call's time when it is absent, and passes it to
  `in_force_view`, which sets `effective_from`, `effective_from_set` and `in_force` on the reply
  from the version states already read. It writes nothing.
- `operation.list` (`type`, `parent`): `pack_list.rs` binds both into
  `sql/operations-to-list.sql`, which keeps the operations opened with that type or typed by a
  typing record naming it, and those opened with that parent. The statement only reads. It writes
  nothing.
- `operation.traces` (`identity`): `pack_trace.rs::traces_read` binds the identity's kind and key
  into `sql/operations-to-trace.sql`, which keeps the operations holding a binding record of that
  identity that no record supersedes, before the cap on the operations read is counted. It writes
  nothing.
- `get` (`fields`): `handlers/get.rs` validates the list before any read, then projects the
  entity, note or edge record already read and checked for visibility through
  `presentation::project_row_fields`, which copies the named top-level keys in memory. Any other
  record kind refuses `fields`. It writes nothing.

`blob.get` accepts `as`, `line_range`, and `char_range` to select UTF-8 text
from verified bytes after hydration. These parameters do not write an object.

- `git.runs` (`repo`, `workflow`, `branch`, `event`, `status`, `limit`):
  `actions.rs::handle_runs` resolves the repository, selects a workflow or all
  runs, applies literal filters and bounds the result. It only reads GitHub.
- `git.run_jobs` (`repo`, `run_id`): `actions.rs::handle_run_jobs` resolves
  the repository and reads the run and its current attempt's jobs. Neither
  listing stores a log. `git.job_log` publishes a blob and is classified as
  `Write` alongside `git.check_log`.

`tool.read` (`tool`, `start_line`, `end_line`) resolves the registry row, evaluates its decision
without a receipt, reads the body rendition and returns the selected lines of the hydrated text.
The line bounds do not write.

## Validation

Run the existing census target both with default features and with the linked
optional packs. The target contains the two existing classification tests and
three parameter guard tests; a zero-test result is not evidence of coverage.

```sh
cargo test -p kkernel --test gate_operation_census -- --nocapture
cargo test -p kkernel --test gate_operation_census --features pack-agent,pack-telemetry,pack-web,pack-formal,pack-moodboard -- --nocapture
```

The synthetic metadata control checks that an added parameter, a changed type, a
changed required flag, and an added read handler each fail the same comparison
used for the registered handlers. It dispatches no operation.
