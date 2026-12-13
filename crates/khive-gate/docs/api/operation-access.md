# Built-in operation access classification

This is the explicit operation table for `[gate].deny_writes_for`, defined by
[ADR-129 Amendment 3](../../../../docs/adr/ADR-129-fail-closed-gate-default.md).
`Read` permits retrieval/calculation and existing incidental audit, cache, and
maintenance effects. `Write` covers caller-requested domain mutations, lifecycle
and control changes, ingestion, external effects, generated persistent artifacts,
and explicit maintenance. Speech-act categories do not determine access.

`gtd.census` performs an aggregate SQL read on the bound notes backend and does
not acquire a writer, repair timestamps, or infer their units.
`gtd.repair` is classified as `Write`, including its default dry run, because
the same verb can explicitly apply caller-specified repairs.

Only an explicit `Read` permits an enrolled, pattern-matched caller. Unknown,
unloaded, dynamically mounted, or third-party names without a classification are
denied. Internal subhandlers and aliases receive no exemption. Handler additions
must pass the production registry census; unknown-to-deny fallback does not count
as an explicit classification. Optional moodboard handlers are included here even
when that feature is not built. Workspace and formal declare no handlers.

The implementation is [operation.rs](../../src/operation.rs). Its classifier
version is part of every nonempty restriction's policy fingerprint.
Revision `domain-effects-v6` explicitly classifies `git.update_ref` as
`Write`. Adding this classification changes that identity even though unknown
operations were already denied. Empty restrictions retain their enrollment-only
fingerprint.
Revision `domain-effects-v7` classifies the internal
`comm.cleanup_expired_quarantine` subhandler as `Write`: a caller-requested
maintenance tick hard-deletes due quarantine notes and their attachment rows.
Its bounded scope and internal-only visibility do not make that deletion a read.
Revision `domain-effects-v8` classifies `session.stats` as `Read` because it
calculates aggregate store statistics without a domain write, and
`session.vacuum` as `Write` because it explicitly compacts the store.
Revision `domain-effects-v9` classifies `blob.import` and `blob.export` as `Write`: importing publishes an object and exporting writes a server file.

Revision `domain-effects-v10` classifies `comm.transport_status` as `Read`: it reads
namespace-scoped sender records and receipts without changing transport metadata.

Revision `domain-effects-v11` classifies `brain.event_page` as `Read`: it pages stored
event rows inside the caller's visible namespaces and writes nothing.

Revision `domain-effects-v12` classifies `knowledge.export` as `Read`: it renders the
selected namespace's live corpus rows as JSONL in the response and writes no file and no row.

Revision `domain-effects-v13` classifies `comm.suppression_add` and `comm.suppression_remove` as
`Write`: they insert or delete suppression rows that change future email admission.
`comm.suppression_list` is `Read`: it returns the stored suppression rows and writes none.

Revision `domain-effects-v15` classifies `knowledge.lint` as `Write`, including
inspection and stats-only requests: the same verb can explicitly apply guarded
graph repairs. Read access does not authorize its requested fix effects.

Revision `domain-effects-v16` classifies `comm.withheld_body` as `Write`, like `comm.read`:
every call, allowed or refused, appends an audit event, and an allowed call returns the
original bytes of a withheld external message.

Revision `domain-effects-v17` classifies `schema` as `Read`: it projects loaded
registry declarations without reading or mutating graph records. Ordinary Gate
admission and configured dispatch audit behavior still apply.

Revision `domain-effects-v18` classifies `apply_changeset` as `Write`: it applies an ordered
canonical change-set as one writer transaction. The wrapper also checks each constituent
operation under its own verb and the applying caller.

Revision `domain-effects-v19` classifies `code.deps`, `code.list` and `code.search` as
`Read`: they query one registered map through its read-only rollback-mode connection.
Name scoring and pagination tokens are computed in memory; they perform no ingest,
schema migration, checkpoint or domain write.

Revision `domain-effects-v20` classifies `kg.proposal_cleanup` as `Write`: the
operator-only subhandler archives resolved proposal projection rows. Its internal
visibility does not exempt it from ordinary caller write restrictions.

Revision `domain-effects-v21` classifies `stream.truncate` as `Write`: it removes
a stream prefix and its notes in one transaction.

Revision `domain-effects-v22` classifies `attach` as `Write`: it writes blob bytes and
adds or replaces an existing record's attachment row. Selective hydration through
`get` remains `Read`.

Revision `domain-effects-v23` classifies the charter verbs. `charter.compile`, `charter.get`,
`charter.list`, `charter.runs` and `charter.waiting` are `Read`: they compile or query through a
reader connection and store nothing. `charter.publish`, `charter.vocabulary`, `charter.start`,
`charter.observe`, `charter.sample`, `charter.claim` and `charter.cancel` are `Write`: each
stores a definition, a run, an observation or a state change. `charter.claim` stays `Write`
even where claims are not yet admitted and it refuses without writing.

Revision `domain-effects-v26` classifies `tool.unregister` as `Write`: it
soft-deletes a tool registration, retires matching local policies and revokes
matching local grants. Idempotent retirement remains subject to write admission.

Revision `domain-effects-v27` classifies `comm.quiet` as `Write`: it changes the
process-wide quiet deadline controlling background work. Its state is in memory,
but caller-requested control changes require write permission. Ordinary dispatch
audit retention and failure handling still apply.

Revision `domain-effects-v28` classifies `git.pr_state` as `Read`: it reads one pull
request's state, checks, statuses and reviews from the platform with the caller's
credential and writes no receipt. Like the other gated git reads it dispatches
`tool.check`, so its policy decision row is retained under admission pressure.

Revision `domain-effects-v29` classifies `git.fetch` as `Write`: it moves one
remote-tracking or fetched pull request ref in the clone by compare-and-swap and
writes a durable receipt, so it is admitted as a write like `git.update_ref`.

Revision `domain-effects-v30` classifies `git.pr_edit` and `git.pr_close` as
`Write`: each changes one pull request on the platform (its title or body, or its
state) and writes a durable receipt, so they are admitted as writes like
`git.pr_review`.

Revision `domain-effects-v31` classifies `git.check_log` as `Write`: it changes
nothing on the platform or in the repository, but it stores the log it reads in
the blob store, so it is admitted as a write like `git.diff`.

Revision `domain-effects-v32` classifies `git.branch_delete` as `Write`: it deletes
one local branch by compare-and-delete and writes a durable receipt, so it is
admitted as a write like `git.update_ref`. Its two platform reads change nothing.

Revision `domain-effects-v33` classifies the ten verbs of the forms pack.
`forms.load`, `forms.add_item`, `forms.same`, `forms.split` and `forms.replay`
are `Write`: each commits graph records in one transaction. `forms.resolve`,
`forms.neighbourhood`, `forms.check`, `forms.lint` and `forms.export` are
`Read`: they read the graph and write nothing.

Revision `domain-effects-v34` classifies `git.issue` as `Read`: it reads one
issue and its comments from the platform and writes no receipt and no blob, so
it is admitted as a read like `git.pr_state`.

Revision `domain-effects-v35` classifies the five verbs of the operation pack.
`operation.define`, `operation.open`, `operation.bind` and `operation.record`
are `Write`: each appends definitions, an operation or its records in one
transaction. `operation.frontier` is `Read`: it reads an operation's records and
its pinned type and writes nothing.

Revision `domain-effects-v36` classifies `git.issue_list` and `git.pr_list` as
`Read`: each reads a bounded listing of one repository's issues or pull requests
from the platform and writes no receipt and no blob, so each is admitted as a
read like `git.issue`.

Revision `domain-effects-v37` classifies four verbs added for slot resolution.
`forms.terms` and `forms.subjects` are `Read`: they return the loaded term lists
and one form revision's subjects and write nothing. `operation.resolve` is
`Read`: it reads a type, a form's subjects and the decisions kept beside the type
and writes nothing. `operation.decide` is `Write`: it appends one decision in one
transaction.

Revision `domain-effects-v38` classifies `operation.check` as `Read`: it reads
an operation's records and its pinned type and writes nothing.

Revision `domain-effects-v39` classifies the three forum topic writers as
`Write`. `comm.topic_open` creates a topic and writes its opening post,
`comm.post` writes a numbered post to every current participant, and
`comm.topic_members` changes a topic's participant list.

Revision `domain-effects-v40` classifies `comm.topics` as `Write`: it reads the
caller's forum topics, and with `ack=true` it moves the caller's `seen_number`
on each topic it returned posts for.

Revision `domain-effects-v41` classifies `git.merge` and `git.pr_ready` as
`Write`. `git.merge` writes a merge commit and moves a local branch to it, and
`git.pr_ready` marks a draft pull request ready for review on the platform.

Revision `domain-effects-v42` classifies `tool.correct_source` as `Write`: it
replaces one registry row's source and retires that name's exact `allow`
policies in one transaction.

Revision `domain-effects-v43` classifies `tool.restore` as `Write`: it clears
one registry row's deletion marker and ends the unpinned grants on its name in
one transaction.

Revision `domain-effects-v44` classifies `tool.call` as `Read`, as ADR-180
Amendment 9 item 5 decides. Its own writes are its decision receipt, its
`tool_called` record and the use it spends of the caller's own counted grant.
Every other effect is the target's: the target is dispatched through the verb
registry under the caller's identity, so the gate checks it under its own name
exactly as it checks a direct call. A caller denied writes can reach a read verb
through `tool.call` and is refused a write verb on that inner dispatch. A mounted
tool has no classification here, so a restricting gate denies it on that
dispatch.

Revision `domain-effects-v45` classifies the two records-document verbs of the
operation pack. `operation.export_records` is `Read`: it reads operations and
their records and writes nothing. `operation.import_records` is `Write`: it
appends operations and their records in one transaction.

Revision `domain-effects-v46` classifies the two verbs of the projects pack as
`Read`. `projects.list` reads the project registry and each served store's
schema version, and `projects.describe` counts one project store's records,
proposals and inbox notes; neither writes.

Revision `domain-effects-v47` classifies `git.issue_open` as `Write`: it creates
an issue on the configured remote and records the durable outcome.

Revision `domain-effects-v48` classifies `git.is_ancestor` as `Read`. It compares
two resolved commits without changing a repository or writing an operation receipt.
Like `git.log`, it still requires the existing `tool.check` policy decision write,
so its dispatch audit is not eligible for admission degradation.

Revision `domain-effects-v49` classifies `memory.supersede_census` as `Read`. It
pages stored supersede links in the caller's readable namespaces and changes no
record; its continuation is sealed in the response, not stored. It is not on the
admission degrade-safe list, so its dispatch audit is not eligible for admission
degradation.

Revision `domain-effects-v50` classifies `git.issue_comment` and `git.issue_close`
as `Write`: each changes an issue on the configured remote and records the durable
outcome.

Revision `domain-effects-v51` classifies `git.pr_update_branch` as `Write`: it
asks the configured remote to merge a pull request's base into its head branch
and records the durable outcome.

Revision `domain-effects-v52` classifies `git.check_runs` as `Read`: it reads the
check runs at one commit, or at a branch's head, from the platform with the
caller's credential and writes no receipt and no blob, so it is admitted as a read
like `git.pr_state`. Like the other gated git reads it dispatches `tool.check`, so
its policy decision row is retained under admission pressure.

Revision `domain-effects-v53` classifies `operation.trace` and `operation.traces`
as `Read`: they read operations, their records and the forms pack's lines and
write nothing.

Revision `domain-effects-v54` classifies `operation.list` and `operation.get` as
`Read`: they read operations, their goal and observation records, the newest
word list and, for `list` with a trace key, what `operation.trace` reads, and
write nothing.

Revision `domain-effects-v55` classifies `operation.propose` as `Write`: it reads
the operations of one trace group and the forms pack's lines, then submits a kg
proposal of an operation type and appends one row to the operation pack's
proposal index, both in the namespace the call writes.

Revision `domain-effects-v56` classifies `operation.contract` as `Read` and
`operation.approve` as `Write`. `contract` reads a published operation type, or
the candidate of a proposal in kg's event log, and the approval rows of one
namespace, and writes nothing. `approve` appends one approval row in the
namespace the call writes; the approval that completes a version 1 proposal
also publishes the candidate, writes its working type graph and sends the kg
review that approves the proposal.

Revision `domain-effects-v57` classifies `operation.conform` as `Read`: it reads
one operation's records and a version of a type, the one the operation pins, a
published version or the candidate of a proposal in kg's event log, and writes
nothing.

Revision `domain-effects-v58` classifies `forms.fields` as `Read`: it reads
matching fields and their form bindings and writes nothing.

Revision `domain-effects-v59` classifies `operation.replay` as `Write`: it reads
a published version of a type, the records of the operations it names and the
forms pack's lines, and appends one scoreboard row in the namespace the call
writes.

Revision `domain-effects-v60` classifies `code.coupling`, `code.cycles` and
`code.health` as `Read`: they read one registered code map, named by `map`,
through the read-only code map registry, and write nothing.

Revision `domain-effects-v61` classifies `operation.facts` as `Read`: it reads
one operation's records and the type it pins and writes nothing.

Revision `domain-effects-v62` classifies `git.runs` and `git.run_jobs` as `Read`.
They list workflow runs and jobs without changing the repository. `git.job_log`
is `Write` because it publishes the cleaned log of a completed job to the blob
store, just as `git.check_log` does. All three use repository read access.

Revision `domain-effects-v63` classifies `tool.read` as `Read`: it evaluates the
caller's decision and reads the stored body without writing a receipt.

Revision `domain-effects-v65` classifies `git.check_cancel` and `git.check_rerun` as `Write`.
Both ask the platform to change a workflow run and record an operation receipt.

Revision `domain-effects-v64` classifies `git.pr_comment` as `Write` because it posts a
pull request conversation comment after recording a durable intent.

| Exact name                        | Access | Surface    | Registration                                                                                        |
| --------------------------------- | ------ | ---------- | --------------------------------------------------------------------------------------------------- |
| `agent.kill`                      | Write  | Verb       | [khive-pack-agent/src/pack.rs](../../../khive-pack-agent/src/pack.rs)                               |
| `agent.observe`                   | Read   | Verb       | [khive-pack-agent/src/pack.rs](../../../khive-pack-agent/src/pack.rs)                               |
| `agent.resume`                    | Write  | Verb       | [khive-pack-agent/src/pack.rs](../../../khive-pack-agent/src/pack.rs)                               |
| `agent.spawn`                     | Write  | Verb       | [khive-pack-agent/src/pack.rs](../../../khive-pack-agent/src/pack.rs)                               |
| `agent.suspend`                   | Write  | Verb       | [khive-pack-agent/src/pack.rs](../../../khive-pack-agent/src/pack.rs)                               |
| `apply_changeset`                 | Write  | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `attach`                          | Write  | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `blob.abort`                      | Write  | Verb       | [khive-pack-blob/src/pack.rs](../../../khive-pack-blob/src/pack.rs)                                 |
| `blob.begin`                      | Write  | Verb       | [khive-pack-blob/src/pack.rs](../../../khive-pack-blob/src/pack.rs)                                 |
| `blob.commit`                     | Write  | Verb       | [khive-pack-blob/src/pack.rs](../../../khive-pack-blob/src/pack.rs)                                 |
| `blob.export`                     | Write  | Verb       | [khive-pack-blob/src/pack.rs](../../../khive-pack-blob/src/pack.rs)                                 |
| `blob.get`                        | Read   | Verb       | [khive-pack-blob/src/pack.rs](../../../khive-pack-blob/src/pack.rs)                                 |
| `blob.import`                     | Write  | Verb       | [khive-pack-blob/src/pack.rs](../../../khive-pack-blob/src/pack.rs)                                 |
| `blob.put`                        | Write  | Verb       | [khive-pack-blob/src/pack.rs](../../../khive-pack-blob/src/pack.rs)                                 |
| `blob.put_part`                   | Write  | Verb       | [khive-pack-blob/src/pack.rs](../../../khive-pack-blob/src/pack.rs)                                 |
| `blob.stat`                       | Read   | Verb       | [khive-pack-blob/src/pack.rs](../../../khive-pack-blob/src/pack.rs)                                 |
| `brain.activate`                  | Write  | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs)                       |
| `brain.archive`                   | Write  | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs)                       |
| `brain.auto_feedback`             | Write  | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs)                       |
| `brain.bind`                      | Write  | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs)                       |
| `brain.bindings`                  | Read   | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs)                       |
| `brain.config`                    | Read   | Subhandler | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs)                       |
| `brain.create_profile`            | Write  | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs)                       |
| `brain.deactivate`                | Write  | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs)                       |
| `brain.emit`                      | Write  | Subhandler | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs)                       |
| `brain.event_counts`              | Read   | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs)                       |
| `brain.event_page`                | Read   | Verb       | [khive-pack-brain/src/handlers/event_page.rs](../../../khive-pack-brain/src/handlers/event_page.rs) |
| `brain.events`                    | Read   | Subhandler | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs)                       |
| `brain.feedback`                  | Write  | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs)                       |
| `brain.mark_turn`                 | Write  | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs)                       |
| `brain.profile`                   | Read   | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs)                       |
| `brain.profiles`                  | Read   | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs)                       |
| `brain.record_serve`              | Write  | Subhandler | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs)                       |
| `brain.register_adapter`          | Write  | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs)                       |
| `brain.reset`                     | Write  | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs)                       |
| `brain.resolve`                   | Read   | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs)                       |
| `brain.state`                     | Read   | Subhandler | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs)                       |
| `brain.unbind`                    | Write  | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs)                       |
| `charter.cancel`                  | Write  | Verb       | [khive-pack-charter/src/pack.rs](../../../khive-pack-charter/src/pack.rs)                           |
| `charter.claim`                   | Write  | Verb       | [khive-pack-charter/src/pack.rs](../../../khive-pack-charter/src/pack.rs)                           |
| `charter.compile`                 | Read   | Verb       | [khive-pack-charter/src/pack.rs](../../../khive-pack-charter/src/pack.rs)                           |
| `charter.get`                     | Read   | Verb       | [khive-pack-charter/src/pack.rs](../../../khive-pack-charter/src/pack.rs)                           |
| `charter.list`                    | Read   | Verb       | [khive-pack-charter/src/pack.rs](../../../khive-pack-charter/src/pack.rs)                           |
| `charter.observe`                 | Write  | Verb       | [khive-pack-charter/src/pack.rs](../../../khive-pack-charter/src/pack.rs)                           |
| `charter.publish`                 | Write  | Verb       | [khive-pack-charter/src/pack.rs](../../../khive-pack-charter/src/pack.rs)                           |
| `charter.runs`                    | Read   | Verb       | [khive-pack-charter/src/pack.rs](../../../khive-pack-charter/src/pack.rs)                           |
| `charter.sample`                  | Write  | Verb       | [khive-pack-charter/src/pack.rs](../../../khive-pack-charter/src/pack.rs)                           |
| `charter.start`                   | Write  | Verb       | [khive-pack-charter/src/pack.rs](../../../khive-pack-charter/src/pack.rs)                           |
| `charter.vocabulary`              | Write  | Verb       | [khive-pack-charter/src/pack.rs](../../../khive-pack-charter/src/pack.rs)                           |
| `charter.waiting`                 | Read   | Verb       | [khive-pack-charter/src/pack.rs](../../../khive-pack-charter/src/pack.rs)                           |
| `code.coupling`                   | Read   | Verb       | [khive-pack-code/src/analysis_vocab.rs](../../../khive-pack-code/src/analysis_vocab.rs)             |
| `code.cycles`                     | Read   | Verb       | [khive-pack-code/src/analysis_vocab.rs](../../../khive-pack-code/src/analysis_vocab.rs)             |
| `code.deps`                       | Read   | Verb       | [khive-pack-code/src/read_vocab.rs](../../../khive-pack-code/src/read_vocab.rs)                     |
| `code.health`                     | Read   | Verb       | [khive-pack-code/src/analysis_vocab.rs](../../../khive-pack-code/src/analysis_vocab.rs)             |
| `code.ingest`                     | Write  | Verb       | [khive-pack-code/src/vocab.rs](../../../khive-pack-code/src/vocab.rs)                               |
| `code.list`                       | Read   | Verb       | [khive-pack-code/src/read_vocab.rs](../../../khive-pack-code/src/read_vocab.rs)                     |
| `code.search`                     | Read   | Verb       | [khive-pack-code/src/read_vocab.rs](../../../khive-pack-code/src/read_vocab.rs)                     |
| `comm.cleanup_expired_quarantine` | Write  | Subhandler | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs)                               |
| `comm.cursor_commit`              | Write  | Subhandler | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs)                               |
| `comm.cursor_get`                 | Read   | Subhandler | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs)                               |
| `comm.delivered`                  | Read   | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs)                               |
| `comm.health`                     | Read   | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs)                               |
| `comm.heartbeat`                  | Write  | Subhandler | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs)                               |
| `comm.inbox`                      | Read   | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs)                               |
| `comm.ingest`                     | Write  | Subhandler | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs)                               |
| `comm.mark_read`                  | Write  | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs)                               |
| `comm.post`                       | Write  | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs)                               |
| `comm.probe`                      | Read   | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs)                               |
| `comm.quiet`                      | Write  | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs)                               |
| `comm.read`                       | Write  | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs)                               |
| `comm.reply`                      | Write  | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs)                               |
| `comm.send`                       | Write  | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs)                               |
| `comm.suppression_add`            | Write  | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs)                               |
| `comm.suppression_list`           | Read   | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs)                               |
| `comm.suppression_remove`         | Write  | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs)                               |
| `comm.thread`                     | Read   | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs)                               |
| `comm.topic_members`              | Write  | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs)                               |
| `comm.topic_open`                 | Write  | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs)                               |
| `comm.topics`                     | Write  | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs)                               |
| `comm.transport_status`           | Read   | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs)                               |
| `comm.unread`                     | Read   | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs)                               |
| `comm.withheld_body`              | Write  | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs)                               |
| `context`                         | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `count`                           | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `create`                          | Write  | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `db_diagnostics`                  | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `delete`                          | Write  | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `exec.events`                     | Read   | Verb       | [khive-pack-exec/src/vocab.rs](../../../khive-pack-exec/src/vocab.rs)                               |
| `exec.identity`                   | Read   | Verb       | [khive-pack-exec/src/vocab.rs](../../../khive-pack-exec/src/vocab.rs)                               |
| `exec.receipt`                    | Read   | Verb       | [khive-pack-exec/src/vocab.rs](../../../khive-pack-exec/src/vocab.rs)                               |
| `exec.run`                        | Write  | Verb       | [khive-pack-exec/src/vocab.rs](../../../khive-pack-exec/src/vocab.rs)                               |
| `exec.runs`                       | Read   | Verb       | [khive-pack-exec/src/vocab.rs](../../../khive-pack-exec/src/vocab.rs)                               |
| `exec.tree`                       | Write  | Verb       | [khive-pack-exec/src/vocab.rs](../../../khive-pack-exec/src/vocab.rs)                               |
| `exec.tree_diff`                  | Read   | Verb       | [khive-pack-exec/src/vocab.rs](../../../khive-pack-exec/src/vocab.rs)                               |
| `exec.tree_get`                   | Read   | Verb       | [khive-pack-exec/src/vocab.rs](../../../khive-pack-exec/src/vocab.rs)                               |
| `exec.tree_put`                   | Write  | Verb       | [khive-pack-exec/src/vocab.rs](../../../khive-pack-exec/src/vocab.rs)                               |
| `forms.add_item`                  | Write  | Verb       | [khive-pack-forms/src/pack.rs](../../../khive-pack-forms/src/pack.rs)                               |
| `forms.check`                     | Read   | Verb       | [khive-pack-forms/src/pack.rs](../../../khive-pack-forms/src/pack.rs)                               |
| `forms.export`                    | Read   | Verb       | [khive-pack-forms/src/pack.rs](../../../khive-pack-forms/src/pack.rs)                               |
| `forms.fields`                    | Read   | Verb       | [khive-pack-forms/src/pack.rs](../../../khive-pack-forms/src/pack.rs)                               |
| `forms.lint`                      | Read   | Verb       | [khive-pack-forms/src/pack.rs](../../../khive-pack-forms/src/pack.rs)                               |
| `forms.load`                      | Write  | Verb       | [khive-pack-forms/src/pack.rs](../../../khive-pack-forms/src/pack.rs)                               |
| `forms.neighbourhood`             | Read   | Verb       | [khive-pack-forms/src/pack.rs](../../../khive-pack-forms/src/pack.rs)                               |
| `forms.replay`                    | Write  | Verb       | [khive-pack-forms/src/pack.rs](../../../khive-pack-forms/src/pack.rs)                               |
| `forms.resolve`                   | Read   | Verb       | [khive-pack-forms/src/pack.rs](../../../khive-pack-forms/src/pack.rs)                               |
| `forms.same`                      | Write  | Verb       | [khive-pack-forms/src/pack.rs](../../../khive-pack-forms/src/pack.rs)                               |
| `forms.split`                     | Write  | Verb       | [khive-pack-forms/src/pack.rs](../../../khive-pack-forms/src/pack.rs)                               |
| `forms.subjects`                  | Read   | Verb       | [khive-pack-forms/src/pack.rs](../../../khive-pack-forms/src/pack.rs)                               |
| `forms.terms`                     | Read   | Verb       | [khive-pack-forms/src/pack.rs](../../../khive-pack-forms/src/pack.rs)                               |
| `get`                             | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `git.branch`                      | Write  | Verb       | [khive-pack-git/src/vocab.rs](../../../khive-pack-git/src/vocab.rs)                                 |
| `git.branch_delete`               | Write  | Verb       | [khive-pack-git/src/local_vocab.rs](../../../khive-pack-git/src/local_vocab.rs)                     |
| `git.check_cancel`                | Write  | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                   |
| `git.check_log`                   | Write  | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                   |
| `git.check_rerun`                 | Write  | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                   |
| `git.check_runs`                  | Read   | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                   |
| `git.checkout`                    | Write  | Verb       | [khive-pack-git/src/local_vocab.rs](../../../khive-pack-git/src/local_vocab.rs)                     |
| `git.commit`                      | Write  | Verb       | [khive-pack-git/src/vocab.rs](../../../khive-pack-git/src/vocab.rs)                                 |
| `git.diff`                        | Write  | Verb       | [khive-pack-git/src/local_vocab.rs](../../../khive-pack-git/src/local_vocab.rs)                     |
| `git.digest`                      | Write  | Verb       | [khive-pack-git/src/vocab.rs](../../../khive-pack-git/src/vocab.rs)                                 |
| `git.fetch`                       | Write  | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                   |
| `git.gates`                       | Read   | Verb       | [khive-pack-git/src/local_vocab.rs](../../../khive-pack-git/src/local_vocab.rs)                     |
| `git.ingest_cursor`               | Read   | Verb       | [khive-pack-git/src/vocab.rs](../../../khive-pack-git/src/vocab.rs)                                 |
| `git.is_ancestor`                 | Read   | Verb       | [khive-pack-git/src/local_vocab.rs](../../../khive-pack-git/src/local_vocab.rs)                     |
| `git.issue`                       | Read   | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                   |
| `git.issue_close`                 | Write  | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                   |
| `git.issue_comment`               | Write  | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                   |
| `git.issue_list`                  | Read   | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                   |
| `git.issue_open`                  | Write  | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                   |
| `git.job_log`                     | Write  | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                   |
| `git.init`                        | Write  | Verb       | [khive-pack-git/src/local_vocab.rs](../../../khive-pack-git/src/local_vocab.rs)                     |
| `git.log`                         | Read   | Verb       | [khive-pack-git/src/local_vocab.rs](../../../khive-pack-git/src/local_vocab.rs)                     |
| `git.merge`                       | Write  | Verb       | [khive-pack-git/src/local_vocab.rs](../../../khive-pack-git/src/local_vocab.rs)                     |
| `git.pr_close`                    | Write  | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                   |
| `git.pr_comment`                  | Write  | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                   |
| `git.pr_edit`                     | Write  | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                   |
| `git.pr_list`                     | Read   | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                   |
| `git.pr_merge`                    | Write  | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                   |
| `git.pr_open`                     | Write  | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                   |
| `git.pr_ready`                    | Write  | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                   |
| `git.pr_review`                   | Write  | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                   |
| `git.pr_state`                    | Read   | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                   |
| `git.pr_update_branch`            | Write  | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                   |
| `git.push`                        | Write  | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                   |
| `git.receipts`                    | Read   | Verb       | [khive-pack-git/src/local_vocab.rs](../../../khive-pack-git/src/local_vocab.rs)                     |
| `git.reconcile`                   | Write  | Verb       | [khive-pack-git/src/local_vocab.rs](../../../khive-pack-git/src/local_vocab.rs)                     |
| `git.run_jobs`                    | Read   | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                   |
| `git.runs`                        | Read   | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                   |
| `git.status`                      | Read   | Verb       | [khive-pack-git/src/local_vocab.rs](../../../khive-pack-git/src/local_vocab.rs)                     |
| `git.update_ref`                  | Write  | Verb       | [khive-pack-git/src/local_vocab.rs](../../../khive-pack-git/src/local_vocab.rs)                     |
| `gtd.assign`                      | Write  | Verb       | [khive-pack-gtd/src/vocab.rs](../../../khive-pack-gtd/src/vocab.rs)                                 |
| `gtd.census`                      | Read   | Verb       | [khive-pack-gtd/src/vocab.rs](../../../khive-pack-gtd/src/vocab.rs)                                 |
| `gtd.counts`                      | Read   | Verb       | [khive-pack-gtd/src/vocab.rs](../../../khive-pack-gtd/src/vocab.rs)                                 |
| `gtd.complete`                    | Write  | Verb       | [khive-pack-gtd/src/vocab.rs](../../../khive-pack-gtd/src/vocab.rs)                                 |
| `gtd.next`                        | Read   | Verb       | [khive-pack-gtd/src/vocab.rs](../../../khive-pack-gtd/src/vocab.rs)                                 |
| `gtd.repair`                      | Write  | Verb       | [khive-pack-gtd/src/vocab.rs](../../../khive-pack-gtd/src/vocab.rs)                                 |
| `gtd.revisit`                     | Write  | Verb       | [khive-pack-gtd/src/vocab.rs](../../../khive-pack-gtd/src/vocab.rs)                                 |
| `gtd.tasks`                       | Read   | Verb       | [khive-pack-gtd/src/vocab.rs](../../../khive-pack-gtd/src/vocab.rs)                                 |
| `gtd.transition`                  | Write  | Verb       | [khive-pack-gtd/src/vocab.rs](../../../khive-pack-gtd/src/vocab.rs)                                 |
| `kg.proposal_cleanup`             | Write  | Subhandler | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `knowledge.adjudicate`            | Write  | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs)                     |
| `knowledge.challenge`             | Write  | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs)                     |
| `knowledge.cite`                  | Write  | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs)                     |
| `knowledge.compose`               | Read   | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs)                     |
| `knowledge.delete_atoms`          | Write  | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs)                     |
| `knowledge.edit`                  | Write  | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs)                     |
| `knowledge.eval_retrieval`        | Write  | Subhandler | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs)                     |
| `knowledge.export`                | Read   | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs)                     |
| `knowledge.feedback`              | Write  | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs)                     |
| `knowledge.fold`                  | Read   | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs)                     |
| `knowledge.get`                   | Read   | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs)                     |
| `knowledge.import`                | Write  | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs)                     |
| `knowledge.index`                 | Write  | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs)                     |
| `knowledge.learn`                 | Write  | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs)                     |
| `knowledge.lint`                  | Write  | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs)                     |
| `knowledge.list`                  | Read   | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs)                     |
| `knowledge.search`                | Read   | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs)                     |
| `knowledge.stats`                 | Read   | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs)                     |
| `knowledge.suggest`               | Read   | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs)                     |
| `knowledge.topic`                 | Read   | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs)                     |
| `knowledge.upsert_atoms`          | Write  | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs)                     |
| `knowledge.upsert_domains`        | Write  | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs)                     |
| `link`                            | Write  | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `list`                            | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `memory.apply_batch`              | Write  | Verb       | [khive-pack-memory/src/pack.rs](../../../khive-pack-memory/src/pack.rs)                             |
| `memory.feedback`                 | Write  | Verb       | [khive-pack-memory/src/pack.rs](../../../khive-pack-memory/src/pack.rs)                             |
| `memory.prune`                    | Write  | Verb       | [khive-pack-memory/src/pack.rs](../../../khive-pack-memory/src/pack.rs)                             |
| `memory.recall`                   | Read   | Verb       | [khive-pack-memory/src/pack.rs](../../../khive-pack-memory/src/pack.rs)                             |
| `memory.recall_candidates`        | Read   | Subhandler | [khive-pack-memory/src/pack.rs](../../../khive-pack-memory/src/pack.rs)                             |
| `memory.recall_embed`             | Read   | Subhandler | [khive-pack-memory/src/pack.rs](../../../khive-pack-memory/src/pack.rs)                             |
| `memory.recall_fuse`              | Read   | Subhandler | [khive-pack-memory/src/pack.rs](../../../khive-pack-memory/src/pack.rs)                             |
| `memory.recall_rerank`            | Read   | Subhandler | [khive-pack-memory/src/pack.rs](../../../khive-pack-memory/src/pack.rs)                             |
| `memory.recall_score`             | Read   | Subhandler | [khive-pack-memory/src/pack.rs](../../../khive-pack-memory/src/pack.rs)                             |
| `memory.remember`                 | Write  | Verb       | [khive-pack-memory/src/pack.rs](../../../khive-pack-memory/src/pack.rs)                             |
| `memory.supersede_census`         | Read   | Verb       | [khive-pack-memory/src/pack.rs](../../../khive-pack-memory/src/pack.rs)                             |
| `memory.vacuum`                   | Write  | Verb       | [khive-pack-memory/src/pack.rs](../../../khive-pack-memory/src/pack.rs)                             |
| `merge`                           | Write  | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `moodboard.ingest`                | Write  | Verb       | [khive-pack-moodboard/src/vocab.rs](../../../khive-pack-moodboard/src/vocab.rs)                     |
| `moodboard.judge`                 | Write  | Verb       | [khive-pack-moodboard/src/vocab.rs](../../../khive-pack-moodboard/src/vocab.rs)                     |
| `moodboard.model`                 | Read   | Verb       | [khive-pack-moodboard/src/vocab.rs](../../../khive-pack-moodboard/src/vocab.rs)                     |
| `moodboard.preference`            | Read   | Verb       | [khive-pack-moodboard/src/vocab.rs](../../../khive-pack-moodboard/src/vocab.rs)                     |
| `moodboard.search`                | Read   | Verb       | [khive-pack-moodboard/src/vocab.rs](../../../khive-pack-moodboard/src/vocab.rs)                     |
| `moodboard.serve`                 | Write  | Verb       | [khive-pack-moodboard/src/vocab.rs](../../../khive-pack-moodboard/src/vocab.rs)                     |
| `moodboard.train_preference`      | Write  | Verb       | [khive-pack-moodboard/src/vocab.rs](../../../khive-pack-moodboard/src/vocab.rs)                     |
| `neighbors`                       | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `operation.approve`               | Write  | Verb       | [khive-pack-operation/src/pack.rs](../../../khive-pack-operation/src/pack.rs)                       |
| `operation.bind`                  | Write  | Verb       | [khive-pack-operation/src/pack.rs](../../../khive-pack-operation/src/pack.rs)                       |
| `operation.check`                 | Read   | Verb       | [khive-pack-operation/src/pack.rs](../../../khive-pack-operation/src/pack.rs)                       |
| `operation.conform`               | Read   | Verb       | [khive-pack-operation/src/pack.rs](../../../khive-pack-operation/src/pack.rs)                       |
| `operation.contract`              | Read   | Verb       | [khive-pack-operation/src/pack.rs](../../../khive-pack-operation/src/pack.rs)                       |
| `operation.decide`                | Write  | Verb       | [khive-pack-operation/src/pack.rs](../../../khive-pack-operation/src/pack.rs)                       |
| `operation.define`                | Write  | Verb       | [khive-pack-operation/src/pack.rs](../../../khive-pack-operation/src/pack.rs)                       |
| `operation.export_records`        | Read   | Verb       | [khive-pack-operation/src/pack.rs](../../../khive-pack-operation/src/pack.rs)                       |
| `operation.facts`                 | Read   | Verb       | [khive-pack-operation/src/pack.rs](../../../khive-pack-operation/src/pack.rs)                       |
| `operation.frontier`              | Read   | Verb       | [khive-pack-operation/src/pack.rs](../../../khive-pack-operation/src/pack.rs)                       |
| `operation.get`                   | Read   | Verb       | [khive-pack-operation/src/pack.rs](../../../khive-pack-operation/src/pack.rs)                       |
| `operation.import_records`        | Write  | Verb       | [khive-pack-operation/src/pack.rs](../../../khive-pack-operation/src/pack.rs)                       |
| `operation.list`                  | Read   | Verb       | [khive-pack-operation/src/pack.rs](../../../khive-pack-operation/src/pack.rs)                       |
| `operation.open`                  | Write  | Verb       | [khive-pack-operation/src/pack.rs](../../../khive-pack-operation/src/pack.rs)                       |
| `operation.propose`               | Write  | Verb       | [khive-pack-operation/src/pack.rs](../../../khive-pack-operation/src/pack.rs)                       |
| `operation.record`                | Write  | Verb       | [khive-pack-operation/src/pack.rs](../../../khive-pack-operation/src/pack.rs)                       |
| `operation.replay`                | Write  | Verb       | [khive-pack-operation/src/pack.rs](../../../khive-pack-operation/src/pack.rs)                       |
| `operation.resolve`               | Read   | Verb       | [khive-pack-operation/src/pack.rs](../../../khive-pack-operation/src/pack.rs)                       |
| `operation.trace`                 | Read   | Verb       | [khive-pack-operation/src/pack.rs](../../../khive-pack-operation/src/pack.rs)                       |
| `operation.traces`                | Read   | Verb       | [khive-pack-operation/src/pack.rs](../../../khive-pack-operation/src/pack.rs)                       |
| `projects.describe`               | Read   | Verb       | [khive-pack-projects/src/pack.rs](../../../khive-pack-projects/src/pack.rs)                         |
| `projects.list`                   | Read   | Verb       | [khive-pack-projects/src/pack.rs](../../../khive-pack-projects/src/pack.rs)                         |
| `propose`                         | Write  | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `query`                           | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `resolve`                         | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `restore`                         | Write  | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `review`                          | Write  | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `scan`                            | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `schedule.agenda`                 | Read   | Verb       | [khive-pack-schedule/src/vocab.rs](../../../khive-pack-schedule/src/vocab.rs)                       |
| `schedule.cancel`                 | Write  | Verb       | [khive-pack-schedule/src/vocab.rs](../../../khive-pack-schedule/src/vocab.rs)                       |
| `schedule.remind`                 | Write  | Verb       | [khive-pack-schedule/src/vocab.rs](../../../khive-pack-schedule/src/vocab.rs)                       |
| `schedule.schedule`               | Write  | Verb       | [khive-pack-schedule/src/vocab.rs](../../../khive-pack-schedule/src/vocab.rs)                       |
| `schema`                          | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `search`                          | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `session.export`                  | Read   | Verb       | [khive-pack-session/src/vocab.rs](../../../khive-pack-session/src/vocab.rs)                         |
| `session.list`                    | Read   | Verb       | [khive-pack-session/src/vocab.rs](../../../khive-pack-session/src/vocab.rs)                         |
| `session.resume`                  | Read   | Verb       | [khive-pack-session/src/vocab.rs](../../../khive-pack-session/src/vocab.rs)                         |
| `session.search`                  | Read   | Verb       | [khive-pack-session/src/vocab.rs](../../../khive-pack-session/src/vocab.rs)                         |
| `session.stats`                   | Read   | Verb       | [khive-pack-session/src/vocab.rs](../../../khive-pack-session/src/vocab.rs)                         |
| `session.store`                   | Write  | Verb       | [khive-pack-session/src/vocab.rs](../../../khive-pack-session/src/vocab.rs)                         |
| `session.vacuum`                  | Write  | Verb       | [khive-pack-session/src/vocab.rs](../../../khive-pack-session/src/vocab.rs)                         |
| `stats`                           | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `stream.append`                   | Write  | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `stream.batch`                    | Write  | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `stream.read`                     | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `stream.stat`                     | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `stream.truncate`                 | Write  | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `telemetry.channels`              | Read   | Verb       | [khive-pack-telemetry/src/pack.rs](../../../khive-pack-telemetry/src/pack.rs)                       |
| `telemetry.counts`                | Read   | Verb       | [khive-pack-telemetry/src/pack.rs](../../../khive-pack-telemetry/src/pack.rs)                       |
| `telemetry.emit`                  | Write  | Verb       | [khive-pack-telemetry/src/pack.rs](../../../khive-pack-telemetry/src/pack.rs)                       |
| `telemetry.read`                  | Read   | Verb       | [khive-pack-telemetry/src/pack.rs](../../../khive-pack-telemetry/src/pack.rs)                       |
| `tool.call`                       | Read   | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs)                               |
| `tool.check`                      | Read   | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs)                               |
| `tool.correct_source`             | Write  | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs)                               |
| `tool.deny`                       | Write  | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs)                               |
| `tool.describe`                   | Read   | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs)                               |
| `tool.grant`                      | Write  | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs)                               |
| `tool.ingest`                     | Write  | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs)                               |
| `tool.list`                       | Read   | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs)                               |
| `tool.policies`                   | Read   | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs)                               |
| `tool.policy`                     | Write  | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs)                               |
| `tool.policy_delete`              | Write  | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs)                               |
| `tool.read`                       | Read   | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs)                               |
| `tool.register`                   | Write  | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs)                               |
| `tool.request`                    | Write  | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs)                               |
| `tool.requests`                   | Read   | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs)                               |
| `tool.restore`                    | Write  | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs)                               |
| `tool.revoke`                     | Write  | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs)                               |
| `tool.suggest`                    | Read   | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs)                               |
| `tool.unregister`                 | Write  | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs)                               |
| `traverse`                        | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `update`                          | Write  | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `verbs`                           | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `web.extract`                     | Write  | Verb       | [khive-pack-web/src/vocab.rs](../../../khive-pack-web/src/vocab.rs)                                 |
| `web.fetch`                       | Write  | Verb       | [khive-pack-web/src/vocab.rs](../../../khive-pack-web/src/vocab.rs)                                 |
| `web.ingest`                      | Write  | Verb       | [khive-pack-web/src/vocab.rs](../../../khive-pack-web/src/vocab.rs)                                 |
| `web.refresh`                     | Write  | Verb       | [khive-pack-web/src/vocab.rs](../../../khive-pack-web/src/vocab.rs)                                 |
| `web.search`                      | Write  | Verb       | [khive-pack-web/src/vocab.rs](../../../khive-pack-web/src/vocab.rs)                                 |
| `whoami`                          | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |
| `withdraw`                        | Write  | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                     |

## Runtime pseudo-verbs

| Exact name          | Access | Authority                                                                                                |
| ------------------- | ------ | -------------------------------------------------------------------------------------------------------- |
| `authorize`         | Write  | Mints a primary read/write token; both `authorize` and `authorize_with_visibility` check this name.      |
| `authorize.visible` | Read   | Checks one additional read namespace only after the primary broad-token check; alone it grants no token. |

See [runtime token minting](../../../khive-runtime/src/runtime.rs#L1086).

## Effects that names alone do not reveal

- `comm.read` and `comm.mark_read` change read flags. Both are Write.
  `brain.emit` is the deprecated Write alias of `brain.feedback`.
- `tool.policy_delete` persists retirement metadata on the exact live policy
  row and changes future policy decisions. It is Write, like `tool.policy`.
- `git.diff`, `git.check_log`, `git.job_log` and `git.checkout` publish artifacts or receipts.
  `git.reconcile` changes receipt state. `exec.tree` persists a manifest. They are Write despite possible
  read-oriented names. `exec.tree_diff` only returns a comparison and is Read.
- `knowledge.fold` computes a result from supplied candidates and is Read;
  `knowledge.eval_retrieval` persists evaluation runs and is Write.
- `session.resume` and `session.export` return stored data; they do not resume a
  process or write an export file. `agent.resume` controls a process and is Write.
- `memory.vacuum` and `session.vacuum` explicitly request maintenance and are
  Write. `session.stats` reports database-wide aggregates, so its `Read`
  classification presumes the supported one-store-per-tenant deployment shape
  in [ADR-007 Rule 9](../../../../docs/adr/ADR-007-namespace.md). `db_diagnostics`
  is Read, including its existing PASSIVE checkpoint I/O; `comm.cursor_get` may
  lazily initialize its cursor schema, and `comm.suppression_list` its suppression
  table. Search/recall may persist normal telemetry.
- `memory.recall` is Read, but its nested `brain.record_serve` dispatch keeps the
  same actor and is Write. For a restricted actor the ledger call is denied and
  warned; recall results still return, and its direct RecallExecuted telemetry
  may persist. There is no internal privilege bypass. See
  [recall tracking](../../../khive-pack-memory/src/handlers/recall.rs#L1143).
- Existing `help=true` schema introspection returns before the gate and handler;
  it may describe a Write verb but cannot execute it.

Dry-run, no-op, or abstention arguments do not weaken a Write classification.
This contract does not provide zero persistent-write read-only execution, live
revocation of held tokens, or isolation from a same-UID caller changing its
configuration/actor label.
