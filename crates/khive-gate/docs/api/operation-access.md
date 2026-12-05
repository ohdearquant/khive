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

| Exact name                        | Access | Surface    | Registration                                                                                            |
| --------------------------------- | ------ | ---------- | ------------------------------------------------------------------------------------------------------- |
| `agent.kill`                      | Write  | Verb       | [khive-pack-agent/src/pack.rs](../../../khive-pack-agent/src/pack.rs#L101)                              |
| `agent.observe`                   | Read   | Verb       | [khive-pack-agent/src/pack.rs](../../../khive-pack-agent/src/pack.rs#L60)                               |
| `agent.resume`                    | Write  | Verb       | [khive-pack-agent/src/pack.rs](../../../khive-pack-agent/src/pack.rs#L88)                               |
| `agent.spawn`                     | Write  | Verb       | [khive-pack-agent/src/pack.rs](../../../khive-pack-agent/src/pack.rs#L13)                               |
| `agent.suspend`                   | Write  | Verb       | [khive-pack-agent/src/pack.rs](../../../khive-pack-agent/src/pack.rs#L74)                               |
| `apply_changeset`                 | Write  | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                         |
| `attach`                          | Write  | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                         |
| `blob.abort`                      | Write  | Verb       | [khive-pack-blob/src/pack.rs](../../../khive-pack-blob/src/pack.rs#L133)                                |
| `blob.begin`                      | Write  | Verb       | [khive-pack-blob/src/pack.rs](../../../khive-pack-blob/src/pack.rs#L67)                                 |
| `blob.commit`                     | Write  | Verb       | [khive-pack-blob/src/pack.rs](../../../khive-pack-blob/src/pack.rs#L118)                                |
| `blob.export`                     | Write  | Verb       | [khive-pack-blob/src/pack.rs](../../../khive-pack-blob/src/pack.rs)                                     |
| `blob.get`                        | Read   | Verb       | [khive-pack-blob/src/pack.rs](../../../khive-pack-blob/src/pack.rs#L28)                                 |
| `blob.import`                     | Write  | Verb       | [khive-pack-blob/src/pack.rs](../../../khive-pack-blob/src/pack.rs)                                     |
| `blob.put`                        | Write  | Verb       | [khive-pack-blob/src/pack.rs](../../../khive-pack-blob/src/pack.rs#L13)                                 |
| `blob.put_part`                   | Write  | Verb       | [khive-pack-blob/src/pack.rs](../../../khive-pack-blob/src/pack.rs#L89)                                 |
| `blob.stat`                       | Read   | Verb       | [khive-pack-blob/src/pack.rs](../../../khive-pack-blob/src/pack.rs#L52)                                 |
| `brain.activate`                  | Write  | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs#L233)                      |
| `brain.archive`                   | Write  | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs#L259)                      |
| `brain.auto_feedback`             | Write  | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs#L347)                      |
| `brain.bind`                      | Write  | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs#L495)                      |
| `brain.bindings`                  | Read   | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs#L574)                      |
| `brain.config`                    | Read   | Subhandler | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs#L48)                       |
| `brain.create_profile`            | Write  | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs#L610)                      |
| `brain.deactivate`                | Write  | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs#L246)                      |
| `brain.emit`                      | Write  | Subhandler | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs#L684)                      |
| `brain.event_counts`              | Read   | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs#L77)                       |
| `brain.event_page`                | Read   | Verb       | [khive-pack-brain/src/handlers/event_page.rs](../../../khive-pack-brain/src/handlers/event_page.rs#L16) |
| `brain.events`                    | Read   | Subhandler | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs#L61)                       |
| `brain.feedback`                  | Write  | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs#L285)                      |
| `brain.mark_turn`                 | Write  | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs#L473)                      |
| `brain.profile`                   | Read   | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs#L190)                      |
| `brain.profiles`                  | Read   | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs#L177)                      |
| `brain.record_serve`              | Write  | Subhandler | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs#L425)                      |
| `brain.register_adapter`          | Write  | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs#L646)                      |
| `brain.reset`                     | Write  | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs#L272)                      |
| `brain.resolve`                   | Read   | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs#L203)                      |
| `brain.state`                     | Read   | Subhandler | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs#L41)                       |
| `brain.unbind`                    | Write  | Verb       | [khive-pack-brain/src/handlers.rs](../../../khive-pack-brain/src/handlers.rs#L538)                      |
| `charter.cancel`                  | Write  | Verb       | [khive-pack-charter/src/pack.rs](../../../khive-pack-charter/src/pack.rs#L229)                          |
| `charter.claim`                   | Write  | Verb       | [khive-pack-charter/src/pack.rs](../../../khive-pack-charter/src/pack.rs#L222)                          |
| `charter.compile`                 | Read   | Verb       | [khive-pack-charter/src/pack.rs](../../../khive-pack-charter/src/pack.rs#L141)                          |
| `charter.get`                     | Read   | Verb       | [khive-pack-charter/src/pack.rs](../../../khive-pack-charter/src/pack.rs#L255)                          |
| `charter.list`                    | Read   | Verb       | [khive-pack-charter/src/pack.rs](../../../khive-pack-charter/src/pack.rs#L280)                          |
| `charter.observe`                 | Write  | Verb       | [khive-pack-charter/src/pack.rs](../../../khive-pack-charter/src/pack.rs#L178)                          |
| `charter.publish`                 | Write  | Verb       | [khive-pack-charter/src/pack.rs](../../../khive-pack-charter/src/pack.rs#L148)                          |
| `charter.runs`                    | Read   | Verb       | [khive-pack-charter/src/pack.rs](../../../khive-pack-charter/src/pack.rs#L266)                          |
| `charter.sample`                  | Write  | Verb       | [khive-pack-charter/src/pack.rs](../../../khive-pack-charter/src/pack.rs#L198)                          |
| `charter.start`                   | Write  | Verb       | [khive-pack-charter/src/pack.rs](../../../khive-pack-charter/src/pack.rs#L162)                          |
| `charter.vocabulary`              | Write  | Verb       | [khive-pack-charter/src/pack.rs](../../../khive-pack-charter/src/pack.rs#L155)                          |
| `charter.waiting`                 | Read   | Verb       | [khive-pack-charter/src/pack.rs](../../../khive-pack-charter/src/pack.rs#L241)                          |
| `code.deps`                       | Read   | Verb       | [khive-pack-code/src/read_vocab.rs](../../../khive-pack-code/src/read_vocab.rs)                         |
| `code.ingest`                     | Write  | Verb       | [khive-pack-code/src/vocab.rs](../../../khive-pack-code/src/vocab.rs#L11)                               |
| `code.list`                       | Read   | Verb       | [khive-pack-code/src/read_vocab.rs](../../../khive-pack-code/src/read_vocab.rs)                         |
| `code.search`                     | Read   | Verb       | [khive-pack-code/src/read_vocab.rs](../../../khive-pack-code/src/read_vocab.rs)                         |
| `comm.cleanup_expired_quarantine` | Write  | Subhandler | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs#L523)                              |
| `comm.cursor_commit`              | Write  | Subhandler | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs#L675)                              |
| `comm.cursor_get`                 | Read   | Subhandler | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs#L651)                              |
| `comm.delivered`                  | Read   | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs#L104)                              |
| `comm.health`                     | Read   | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs#L569)                              |
| `comm.heartbeat`                  | Write  | Subhandler | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs#L485)                              |
| `comm.inbox`                      | Read   | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs#L122)                              |
| `comm.ingest`                     | Write  | Subhandler | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs#L379)                              |
| `comm.mark_read`                  | Write  | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs#L271)                              |
| `comm.post`                       | Write  | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs)                                   |
| `comm.probe`                      | Read   | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs#L609)                              |
| `comm.quiet`                      | Write  | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs)                                   |
| `comm.read`                       | Write  | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs#L249)                              |
| `comm.reply`                      | Write  | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs#L300)                              |
| `comm.send`                       | Write  | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs#L47)                               |
| `comm.suppression_add`            | Write  | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs#L22)                               |
| `comm.suppression_list`           | Read   | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs#L65)                               |
| `comm.suppression_remove`         | Write  | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs#L101)                              |
| `comm.thread`                     | Read   | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs#L336)                              |
| `comm.topic_members`              | Write  | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs)                                   |
| `comm.topic_open`                 | Write  | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs)                                   |
| `comm.topics`                     | Write  | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs)                                   |
| `comm.transport_status`           | Read   | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs#L139)                              |
| `comm.unread`                     | Read   | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs#L293)                              |
| `comm.withheld_body`              | Write  | Verb       | [khive-pack-comm/src/vocab.rs](../../../khive-pack-comm/src/vocab.rs#L130)                              |
| `context`                         | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs#L1091)                   |
| `count`                           | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs#L19)                     |
| `create`                          | Write  | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs#L71)                     |
| `db_diagnostics`                  | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs#L1436)                   |
| `delete`                          | Write  | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs#L594)                    |
| `exec.events`                     | Read   | Verb       | [khive-pack-exec/src/vocab.rs](../../../khive-pack-exec/src/vocab.rs#L136)                              |
| `exec.identity`                   | Read   | Verb       | [khive-pack-exec/src/vocab.rs](../../../khive-pack-exec/src/vocab.rs#L147)                              |
| `exec.receipt`                    | Read   | Verb       | [khive-pack-exec/src/vocab.rs](../../../khive-pack-exec/src/vocab.rs#L113)                              |
| `exec.run`                        | Write  | Verb       | [khive-pack-exec/src/vocab.rs](../../../khive-pack-exec/src/vocab.rs#L95)                               |
| `exec.runs`                       | Read   | Verb       | [khive-pack-exec/src/vocab.rs](../../../khive-pack-exec/src/vocab.rs#L123)                              |
| `exec.tree`                       | Write  | Verb       | [khive-pack-exec/src/vocab.rs](../../../khive-pack-exec/src/vocab.rs#L56)                               |
| `exec.tree_diff`                  | Read   | Verb       | [khive-pack-exec/src/vocab.rs](../../../khive-pack-exec/src/vocab.rs#L84)                               |
| `exec.tree_get`                   | Read   | Verb       | [khive-pack-exec/src/vocab.rs](../../../khive-pack-exec/src/vocab.rs#L66)                               |
| `exec.tree_put`                   | Write  | Verb       | [khive-pack-exec/src/vocab.rs](../../../khive-pack-exec/src/vocab.rs#L73)                               |
| `forms.add_item`                  | Write  | Verb       | [khive-pack-forms/src/pack.rs](../../../khive-pack-forms/src/pack.rs#L51)                               |
| `forms.check`                     | Read   | Verb       | [khive-pack-forms/src/pack.rs](../../../khive-pack-forms/src/pack.rs#L129)                              |
| `forms.export`                    | Read   | Verb       | [khive-pack-forms/src/pack.rs](../../../khive-pack-forms/src/pack.rs#L146)                              |
| `forms.lint`                      | Read   | Verb       | [khive-pack-forms/src/pack.rs](../../../khive-pack-forms/src/pack.rs#L139)                              |
| `forms.load`                      | Write  | Verb       | [khive-pack-forms/src/pack.rs](../../../khive-pack-forms/src/pack.rs#L44)                               |
| `forms.neighbourhood`             | Read   | Verb       | [khive-pack-forms/src/pack.rs](../../../khive-pack-forms/src/pack.rs#L102)                              |
| `forms.replay`                    | Write  | Verb       | [khive-pack-forms/src/pack.rs](../../../khive-pack-forms/src/pack.rs#L153)                              |
| `forms.resolve`                   | Read   | Verb       | [khive-pack-forms/src/pack.rs](../../../khive-pack-forms/src/pack.rs#L90)                               |
| `forms.same`                      | Write  | Verb       | [khive-pack-forms/src/pack.rs](../../../khive-pack-forms/src/pack.rs#L63)                               |
| `forms.split`                     | Write  | Verb       | [khive-pack-forms/src/pack.rs](../../../khive-pack-forms/src/pack.rs#L75)                               |
| `forms.subjects`                  | Read   | Verb       | [khive-pack-forms/src/pack.rs](../../../khive-pack-forms/src/pack.rs#L119)                              |
| `forms.terms`                     | Read   | Verb       | [khive-pack-forms/src/pack.rs](../../../khive-pack-forms/src/pack.rs#L112)                              |
| `get`                             | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs#L203)                    |
| `git.branch`                      | Write  | Verb       | [khive-pack-git/src/vocab.rs](../../../khive-pack-git/src/vocab.rs#L200)                                |
| `git.branch_delete`               | Write  | Verb       | [khive-pack-git/src/local_vocab.rs](../../../khive-pack-git/src/local_vocab.rs)                         |
| `git.check_log`                   | Write  | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                       |
| `git.checkout`                    | Write  | Verb       | [khive-pack-git/src/local_vocab.rs](../../../khive-pack-git/src/local_vocab.rs#L30)                     |
| `git.commit`                      | Write  | Verb       | [khive-pack-git/src/vocab.rs](../../../khive-pack-git/src/vocab.rs#L157)                                |
| `git.diff`                        | Write  | Verb       | [khive-pack-git/src/local_vocab.rs](../../../khive-pack-git/src/local_vocab.rs#L37)                     |
| `git.digest`                      | Write  | Verb       | [khive-pack-git/src/vocab.rs](../../../khive-pack-git/src/vocab.rs#L106)                                |
| `git.fetch`                       | Write  | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                       |
| `git.gates`                       | Read   | Verb       | [khive-pack-git/src/local_vocab.rs](../../../khive-pack-git/src/local_vocab.rs#L57)                     |
| `git.ingest_cursor`               | Read   | Verb       | [khive-pack-git/src/vocab.rs](../../../khive-pack-git/src/vocab.rs#L84)                                 |
| `git.is_ancestor`                 | Read   | Verb       | [khive-pack-git/src/local_vocab.rs](../../../khive-pack-git/src/local_vocab.rs)                         |
| `git.issue`                       | Read   | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                       |
| `git.issue_list`                  | Read   | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                       |
| `git.issue_open`                  | Write  | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                       |
| `git.init`                        | Write  | Verb       | [khive-pack-git/src/local_vocab.rs](../../../khive-pack-git/src/local_vocab.rs#L96)                     |
| `git.log`                         | Read   | Verb       | [khive-pack-git/src/local_vocab.rs](../../../khive-pack-git/src/local_vocab.rs#L83)                     |
| `git.merge`                       | Write  | Verb       | [khive-pack-git/src/local_vocab.rs](../../../khive-pack-git/src/local_vocab.rs)                         |
| `git.pr_close`                    | Write  | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                       |
| `git.pr_edit`                     | Write  | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                       |
| `git.pr_list`                     | Read   | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                       |
| `git.pr_merge`                    | Write  | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs#L78)                   |
| `git.pr_open`                     | Write  | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs#L47)                   |
| `git.pr_ready`                    | Write  | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                       |
| `git.pr_review`                   | Write  | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs#L63)                   |
| `git.pr_state`                    | Read   | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs)                       |
| `git.push`                        | Write  | Verb       | [khive-pack-git/src/remote_vocab.rs](../../../khive-pack-git/src/remote_vocab.rs#L33)                   |
| `git.receipts`                    | Read   | Verb       | [khive-pack-git/src/local_vocab.rs](../../../khive-pack-git/src/local_vocab.rs#L44)                     |
| `git.reconcile`                   | Write  | Verb       | [khive-pack-git/src/local_vocab.rs](../../../khive-pack-git/src/local_vocab.rs#L64)                     |
| `git.status`                      | Read   | Verb       | [khive-pack-git/src/local_vocab.rs](../../../khive-pack-git/src/local_vocab.rs#L72)                     |
| `git.update_ref`                  | Write  | Verb       | [khive-pack-git/src/local_vocab.rs](../../../khive-pack-git/src/local_vocab.rs#L24)                     |
| `gtd.assign`                      | Write  | Verb       | [khive-pack-gtd/src/vocab.rs](../../../khive-pack-gtd/src/vocab.rs#L98)                                 |
| `gtd.census`                      | Read   | Verb       | [khive-pack-gtd/src/vocab.rs](../../../khive-pack-gtd/src/vocab.rs#L98)                                 |
| `gtd.counts`                      | Read   | Verb       | [khive-pack-gtd/src/vocab.rs](../../../khive-pack-gtd/src/vocab.rs#L140)                                |
| `gtd.complete`                    | Write  | Verb       | [khive-pack-gtd/src/vocab.rs](../../../khive-pack-gtd/src/vocab.rs#L225)                                |
| `gtd.next`                        | Read   | Verb       | [khive-pack-gtd/src/vocab.rs](../../../khive-pack-gtd/src/vocab.rs#L191)                                |
| `gtd.repair`                      | Write  | Verb       | [khive-pack-gtd/src/vocab.rs](../../../khive-pack-gtd/src/vocab.rs)                                     |
| `gtd.revisit`                     | Write  | Verb       | [khive-pack-gtd/src/vocab.rs](../../../khive-pack-gtd/src/vocab.rs)                                     |
| `gtd.tasks`                       | Read   | Verb       | [khive-pack-gtd/src/vocab.rs](../../../khive-pack-gtd/src/vocab.rs#L271)                                |
| `gtd.transition`                  | Write  | Verb       | [khive-pack-gtd/src/vocab.rs](../../../khive-pack-gtd/src/vocab.rs#L353)                                |
| `kg.proposal_cleanup`             | Write  | Subhandler | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                         |
| `knowledge.adjudicate`            | Write  | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs#L578)                    |
| `knowledge.challenge`             | Write  | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs#L542)                    |
| `knowledge.cite`                  | Write  | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs#L651)                    |
| `knowledge.compose`               | Read   | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs#L421)                    |
| `knowledge.delete_atoms`          | Write  | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs#L158)                    |
| `knowledge.edit`                  | Write  | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs#L488)                    |
| `knowledge.eval_retrieval`        | Write  | Subhandler | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs#L187)                    |
| `knowledge.export`                | Read   | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs#L82)                     |
| `knowledge.feedback`              | Write  | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs#L714)                    |
| `knowledge.fold`                  | Read   | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs#L236)                    |
| `knowledge.get`                   | Read   | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs#L63)                     |
| `knowledge.import`                | Write  | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs#L512)                    |
| `knowledge.index`                 | Write  | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs#L200)                    |
| `knowledge.learn`                 | Write  | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs#L615)                    |
| `knowledge.lint`                  | Write  | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs)                         |
| `knowledge.list`                  | Read   | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs#L85)                     |
| `knowledge.search`                | Read   | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs#L286)                    |
| `knowledge.stats`                 | Read   | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs#L180)                    |
| `knowledge.suggest`               | Read   | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs#L392)                    |
| `knowledge.topic`                 | Read   | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs#L684)                    |
| `knowledge.upsert_atoms`          | Write  | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs#L28)                     |
| `knowledge.upsert_domains`        | Write  | Verb       | [khive-pack-knowledge/src/vocab.rs](../../../khive-pack-knowledge/src/vocab.rs#L50)                     |
| `link`                            | Write  | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs#L809)                    |
| `list`                            | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs#L244)                    |
| `memory.apply_batch`              | Write  | Verb       | [khive-pack-memory/src/pack.rs](../../../khive-pack-memory/src/pack.rs#L484)                            |
| `memory.feedback`                 | Write  | Verb       | [khive-pack-memory/src/pack.rs](../../../khive-pack-memory/src/pack.rs#L173)                            |
| `memory.prune`                    | Write  | Verb       | [khive-pack-memory/src/pack.rs](../../../khive-pack-memory/src/pack.rs#L390)                            |
| `memory.recall`                   | Read   | Verb       | [khive-pack-memory/src/pack.rs](../../../khive-pack-memory/src/pack.rs#L196)                            |
| `memory.recall_candidates`        | Read   | Subhandler | [khive-pack-memory/src/pack.rs](../../../khive-pack-memory/src/pack.rs#L360)                            |
| `memory.recall_embed`             | Read   | Subhandler | [khive-pack-memory/src/pack.rs](../../../khive-pack-memory/src/pack.rs#L347)                            |
| `memory.recall_fuse`              | Read   | Subhandler | [khive-pack-memory/src/pack.rs](../../../khive-pack-memory/src/pack.rs#L367)                            |
| `memory.recall_rerank`            | Read   | Subhandler | [khive-pack-memory/src/pack.rs](../../../khive-pack-memory/src/pack.rs#L375)                            |
| `memory.recall_score`             | Read   | Subhandler | [khive-pack-memory/src/pack.rs](../../../khive-pack-memory/src/pack.rs#L382)                            |
| `memory.remember`                 | Write  | Verb       | [khive-pack-memory/src/pack.rs](../../../khive-pack-memory/src/pack.rs#L94)                             |
| `memory.vacuum`                   | Write  | Verb       | [khive-pack-memory/src/pack.rs](../../../khive-pack-memory/src/pack.rs#L429)                            |
| `merge`                           | Write  | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs#L648)                    |
| `moodboard.ingest`                | Write  | Verb       | [khive-pack-moodboard/src/vocab.rs](../../../khive-pack-moodboard/src/vocab.rs#L43)                     |
| `moodboard.judge`                 | Write  | Verb       | [khive-pack-moodboard/src/vocab.rs](../../../khive-pack-moodboard/src/vocab.rs#L173)                    |
| `moodboard.model`                 | Read   | Verb       | [khive-pack-moodboard/src/vocab.rs](../../../khive-pack-moodboard/src/vocab.rs#L34)                     |
| `moodboard.preference`            | Read   | Verb       | [khive-pack-moodboard/src/vocab.rs](../../../khive-pack-moodboard/src/vocab.rs#L262)                    |
| `moodboard.search`                | Read   | Verb       | [khive-pack-moodboard/src/vocab.rs](../../../khive-pack-moodboard/src/vocab.rs#L83)                     |
| `moodboard.serve`                 | Write  | Verb       | [khive-pack-moodboard/src/vocab.rs](../../../khive-pack-moodboard/src/vocab.rs#L107)                    |
| `moodboard.train_preference`      | Write  | Verb       | [khive-pack-moodboard/src/vocab.rs](../../../khive-pack-moodboard/src/vocab.rs#L224)                    |
| `neighbors`                       | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs#L944)                    |
| `operation.bind`                  | Write  | Verb       | [khive-pack-operation/src/pack.rs](../../../khive-pack-operation/src/pack.rs#L92)                       |
| `operation.check`                 | Read   | Verb       | [khive-pack-operation/src/pack.rs](../../../khive-pack-operation/src/pack.rs#L132)                      |
| `operation.decide`                | Write  | Verb       | [khive-pack-operation/src/pack.rs](../../../khive-pack-operation/src/pack.rs#L152)                      |
| `operation.define`                | Write  | Verb       | [khive-pack-operation/src/pack.rs](../../../khive-pack-operation/src/pack.rs#L67)                       |
| `operation.export_records`        | Read   | Verb       | [khive-pack-operation/src/pack.rs](../../../khive-pack-operation/src/pack.rs)                           |
| `operation.frontier`              | Read   | Verb       | [khive-pack-operation/src/pack.rs](../../../khive-pack-operation/src/pack.rs#L120)                      |
| `operation.import_records`        | Write  | Verb       | [khive-pack-operation/src/pack.rs](../../../khive-pack-operation/src/pack.rs)                           |
| `operation.open`                  | Write  | Verb       | [khive-pack-operation/src/pack.rs](../../../khive-pack-operation/src/pack.rs#L79)                       |
| `operation.record`                | Write  | Verb       | [khive-pack-operation/src/pack.rs](../../../khive-pack-operation/src/pack.rs#L105)                      |
| `operation.resolve`               | Read   | Verb       | [khive-pack-operation/src/pack.rs](../../../khive-pack-operation/src/pack.rs#L139)                      |
| `projects.describe`               | Read   | Verb       | [khive-pack-projects/src/pack.rs](../../../khive-pack-projects/src/pack.rs#L23)                         |
| `projects.list`                   | Read   | Verb       | [khive-pack-projects/src/pack.rs](../../../khive-pack-projects/src/pack.rs#L14)                         |
| `propose`                         | Write  | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs#L1207)                   |
| `query`                           | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs#L1174)                   |
| `resolve`                         | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs#L1331)                   |
| `restore`                         | Write  | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs#L625)                    |
| `review`                          | Write  | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs#L1272)                   |
| `scan`                            | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs#L1401)                   |
| `schedule.agenda`                 | Read   | Verb       | [khive-pack-schedule/src/vocab.rs](../../../khive-pack-schedule/src/vocab.rs#L106)                      |
| `schedule.cancel`                 | Write  | Verb       | [khive-pack-schedule/src/vocab.rs](../../../khive-pack-schedule/src/vocab.rs#L135)                      |
| `schedule.remind`                 | Write  | Verb       | [khive-pack-schedule/src/vocab.rs](../../../khive-pack-schedule/src/vocab.rs#L25)                       |
| `schedule.schedule`               | Write  | Verb       | [khive-pack-schedule/src/vocab.rs](../../../khive-pack-schedule/src/vocab.rs#L54)                       |
| `schema`                          | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs)                         |
| `search`                          | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs#L716)                    |
| `session.export`                  | Read   | Verb       | [khive-pack-session/src/vocab.rs](../../../khive-pack-session/src/vocab.rs#L171)                        |
| `session.list`                    | Read   | Verb       | [khive-pack-session/src/vocab.rs](../../../khive-pack-session/src/vocab.rs#L115)                        |
| `session.resume`                  | Read   | Verb       | [khive-pack-session/src/vocab.rs](../../../khive-pack-session/src/vocab.rs#L158)                        |
| `session.search`                  | Read   | Verb       | [khive-pack-session/src/vocab.rs](../../../khive-pack-session/src/vocab.rs#L193)                        |
| `session.stats`                   | Read   | Verb       | [khive-pack-session/src/vocab.rs](../../../khive-pack-session/src/vocab.rs#L239)                        |
| `session.store`                   | Write  | Verb       | [khive-pack-session/src/vocab.rs](../../../khive-pack-session/src/vocab.rs#L72)                         |
| `session.vacuum`                  | Write  | Verb       | [khive-pack-session/src/vocab.rs](../../../khive-pack-session/src/vocab.rs#L246)                        |
| `stats`                           | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs#L475)                    |
| `stream.append`                   | Write  | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs#L18)                     |
| `stream.batch`                    | Write  | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs#L57)                     |
| `stream.read`                     | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs#L35)                     |
| `stream.stat`                     | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs#L47)                     |
| `stream.truncate`                 | Write  | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs#L110)                    |
| `telemetry.channels`              | Read   | Verb       | [khive-pack-telemetry/src/pack.rs](../../../khive-pack-telemetry/src/pack.rs#L9)                        |
| `telemetry.counts`                | Read   | Verb       | [khive-pack-telemetry/src/pack.rs](../../../khive-pack-telemetry/src/pack.rs#L113)                      |
| `telemetry.emit`                  | Write  | Verb       | [khive-pack-telemetry/src/pack.rs](../../../khive-pack-telemetry/src/pack.rs#L18)                       |
| `telemetry.read`                  | Read   | Verb       | [khive-pack-telemetry/src/pack.rs](../../../khive-pack-telemetry/src/pack.rs#L60)                       |
| `tool.call`                       | Read   | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs)                                   |
| `tool.check`                      | Read   | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs#L186)                              |
| `tool.correct_source`             | Write  | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs)                                   |
| `tool.deny`                       | Write  | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs#L219)                              |
| `tool.describe`                   | Read   | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs#L167)                              |
| `tool.grant`                      | Write  | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs#L207)                              |
| `tool.ingest`                     | Write  | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs#L141)                              |
| `tool.list`                       | Read   | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs#L174)                              |
| `tool.policies`                   | Read   | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs#L267)                              |
| `tool.policy`                     | Write  | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs#L254)                              |
| `tool.policy_delete`              | Write  | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs#L298)                              |
| `tool.register`                   | Write  | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs#L123)                              |
| `tool.request`                    | Write  | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs#L193)                              |
| `tool.requests`                   | Read   | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs#L241)                              |
| `tool.restore`                    | Write  | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs#L191)                              |
| `tool.revoke`                     | Write  | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs#L230)                              |
| `tool.suggest`                    | Read   | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs#L154)                              |
| `tool.unregister`                 | Write  | Verb       | [khive-pack-tool/src/vocab.rs](../../../khive-pack-tool/src/vocab.rs#L172)                              |
| `traverse`                        | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs#L1017)                   |
| `update`                          | Write  | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs#L495)                    |
| `verbs`                           | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs#L1473)                   |
| `web.extract`                     | Write  | Verb       | [khive-pack-web/src/vocab.rs](../../../khive-pack-web/src/vocab.rs#L90)                                 |
| `web.fetch`                       | Write  | Verb       | [khive-pack-web/src/vocab.rs](../../../khive-pack-web/src/vocab.rs#L8)                                  |
| `web.ingest`                      | Write  | Verb       | [khive-pack-web/src/vocab.rs](../../../khive-pack-web/src/vocab.rs#L131)                                |
| `web.refresh`                     | Write  | Verb       | [khive-pack-web/src/vocab.rs](../../../khive-pack-web/src/vocab.rs#L243)                                |
| `web.search`                      | Write  | Verb       | [khive-pack-web/src/vocab.rs](../../../khive-pack-web/src/vocab.rs#L178)                                |
| `whoami`                          | Read   | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs#L1387)                   |
| `withdraw`                        | Write  | Verb       | [khive-pack-kg/src/handler_defs.rs](../../../khive-pack-kg/src/handler_defs.rs#L1304)                   |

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
- `git.diff`, `git.check_log` and `git.checkout` publish artifacts/receipts; `git.reconcile` changes
  receipt state. `exec.tree` persists a manifest. They are Write despite possible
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
