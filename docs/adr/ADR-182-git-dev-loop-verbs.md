# ADR-182: Git Verbs for the Dev Loop: Trees In and Out, Commit as Actor, Policy-Gated Push, Pull Requests

- **Status**: Accepted (2026-09-09, implemented by the git pack dev-loop verbs)
- **Date**: 2026-09-08
- **Extends**: [ADR-108](ADR-108-git-write-surface.md) and its Amendment 1 (write verbs over an
  allow-listed repo set, force-push denied, hooks disabled; all of it stands),
  [ADR-181](ADR-181-exec-verb-sandboxed-run.md) (the tree manifest)
- **Relates to**: [ADR-180](ADR-180-tool-pack.md) (policy per actor), [ADR-088](ADR-088-git-lifecycle-pack.md)
  (provenance ingest), [ADR-018](ADR-018-authorization-gate.md)

**Implementation ownership (2026-10-22).** The `khive-tree/v1` manifest helpers
live in `khive_runtime::blob_tree`; Exec retains its existing Rust paths as active
re-exports. Git uses the shared helpers and the gate's actor-label API directly,
so its normal crate dependencies do not require Exec or Tool. The manifest bytes,
validation, hydration and call-time `tool.check` requirements are unchanged,
including `policy_unavailable` when Tool is not loaded (Amendments 4–5).

## Context

ADR-108 lets an actor commit, branch and push through khive against repositories an operator has
allow-listed, with the hard rules that make that safe. Three things keep it from carrying a whole
development loop. A repository's content cannot be read into khive as one object, so an agent
without a filesystem cannot see what it is changing, and `git.commit` takes paths in a working tree
the agent has no hands on. Identity is the daemon's: the author is whatever git config says, and the
push uses whatever credential helper the daemon inherits, so "who asked" and "whose permission" are
the same answer. Pull requests are outside khive entirely; the fleet's rule that a second account
reviews is a memory, not a policy. The loop the presentation shows is one pull request end to end
with a second actor approving under its own permissions, every step a receipt. Underlying git and the
GitHub CLI stay underneath; khive adds no format.

## Decision

Verb names below are the proposal; the loop driver's contract tests finalize them.

**Trees in and out.** `git.checkout(repo, ref)` reads the tree at `ref` (`git ls-tree -r` plus object
reads, no working-tree checkout) into blobs and returns an ADR-181 tree manifest reference. `git.diff`
takes either two refs of a repo or two tree references and returns a unified diff as a blob plus a
summary (files, insertions, deletions). `git.commit` accepts `tree` in place of `paths`: the tree is
materialized into a detached, hooks-disabled worktree of the repository at the branch head, the
difference is staged and committed. `repo` remains subject to the ADR-108 allow-list.

**Identity.** The commit author is derived from the calling actor through the `[git_write.actors]`
table (actor label to name, email and credential reference); a caller-supplied `author` is accepted
only when it equals the derived one. The credential reference is a keychain item name; no secret is
stored. An actor without a row falls back to ADR-108 behaviour (the daemon's identity) and the receipt
says `credential: daemon`.

**Push as a policy-gated ref move.** `git.push(repo, branch)` now requires two allows: the ADR-108
allow-list and `tool.check(actor, "git.push")`; the decision and its source id go into the receipt.
Force-push stays denied unconditionally. The push runs with the actor's credential when a row exists.

**Pull requests over the CLI.** `git.pr_open(repo, head, base, title, body)`, `git.pr_review(repo,
number, verdict, body)` with `verdict` in `approve`, `request_changes`, `comment`, and
`git.pr_merge(repo, number, method, subject, body)` with `method` in `squash`, `merge`. Each consults
`tool.check(actor, <verb>)`, runs `gh` with `GH_TOKEN` resolved from the actor's credential reference
and never from the daemon's session, and before any write asserts that the repository slug and
visibility the CLI reports equal the configured expectation for `repo`. `approve` by the actor that
opened the pull request is refused before the CLI runs; the reviewer's decision is what the platform
records afterwards. `pr_merge` passes the administrator flag only when a policy row named
`git.pr_merge.admin` allows it for the actor.

**Receipts.** Every verb writes the ADR-108 audit event with a per-verb kind, carrying actor, repo,
branch or pull request number, the tree references it consumed or produced, the resulting sha or URL,
and the tool policy decision id. `git.receipts(repo, actor, limit)` reads them.

## Acceptance

1. `git.checkout` of a ref returns a tree whose entry count and per-file content match
   `git ls-tree -r` and `git cat-file` at that ref.
2. `git.commit(tree)` produces a commit whose tree equals the materialized manifest; author name and
   email are the actor's row; a caller-supplied `author` that differs is refused; no hook runs
   (ADR-108 Amendment 1 control stays green).
3. `git.push` with a `deny` policy for the actor is refused before any network call; with the check
   removed (mutation control) the push goes through; with `allow` it goes through and the receipt
   names the policy id.
4. `git.pr_open` against a repository whose reported slug differs from the configured one is refused.
5. `git.pr_review(approve)` by the opening actor is refused; by a second actor with its own credential
   row it succeeds and the platform's review state reads approved.
6. `git.pr_merge` with `ask` policy is refused; after `tool.grant` it merges; the merge commit sha is
   in the receipt.
7. Every verb's receipt carries the decision id and the tree or sha it acted on; a refused call has a
   receipt too.
8. Force-push remains denied through every new parameter combination (ADR-108 rule 1 re-run).

## Known rough edges

The GitHub CLI is a runtime dependency of the pull request verbs. The actor credential table is
pack-local until the provider pack owns profiles and credential references. Local merge, rebase and
tags stay out of scope, as in ADR-108. Read-only checkout of a remote goes through the ADR-088 cache
and inherits its bounds.

## Amendment 1 (2026-09-08): credential rule, enforcement order, fork pull requests, checkout scope

Adopted on the first whole-file read against ADR-108. The header's "all of it stands" reads as "all
of it stands except hard rule 4, amended in item 1".

1. **Credential rule (amends ADR-108 hard rule 4).** ADR-108 has khive never become a credential
   broker: writes run on the daemon's own credentials. This record amends that for actor-bound
   operations: a per-actor credential reference is resolved by the daemon at call time, is never
   returned to any caller, is never stored (the table holds keychain reference names only), and the
   receipt names `credential: actor | daemon`. No verb, receipt or error carries a secret value.
2. **Enforcement order.** The Gate (ADR-018) decides first, as today; `tool.check` decides second;
   both decisions are in the receipt; a refusal at either seam is the refusal, and the pack remains
   not the policy author. Where a deployment wants one seam, the Gate consults `tool.check`.
3. **Fork pull requests (ADR-108 fork (d)).** `git.pr_review(approve)` and `git.pr_merge` on a pull
   request whose head repository differs from the base are refused unless a policy row named
   `git.pr_review.fork` or `git.pr_merge.fork` allows the actor; the administrator flag is never
   passed on a fork pull request.
4. **Checkout scope.** `git.checkout` is a read-only object read (`ls-tree` and object reads into
   blobs); it is not the working-tree checkout ADR-108 left out of scope, and it leaves the
   repository's working tree untouched.

Acceptance arms added: 9 no response, receipt or table row contains a credential value (a decoy
value planted in the keychain item is absent from every output); 10 a Gate deny produces a receipt
with the Gate decision and no `tool.check` call; 11 approving a fork pull request without the row is
refused, and a fork merge never carries the administrator flag; 12 `git status` is identical before
and after `git.checkout`.

## Amendment 2 (2026-09-08): exact compares, actor-only credentials, dispositions, receipts

Adopted on the second whole-file read against the loop driver's contract page. Each item is a
contract the driver's tests bind to; the record above stands where not restated, and Amendment 1
item 1 is amended again in item 3.

1. **Exact compares on every ref move.** `git.branch(repo, name, from, expected?)`: `from` is a sha
   or a ref name; when `expected` is given, `from` must resolve to it at call time. The ref is created
   with `git update-ref refs/heads/<name> <sha> <zero-oid>`, a create-only compare-and-swap, so an
   existing ref refuses and nothing is written. `git.commit(repo, branch, tree, message,
   expected_head, session_id?)`: the new commit's parent is `expected_head` and the ref move is
   `update-ref refs/heads/<branch> <new> <expected_head>`; a tip elsewhere refuses before any ref
   moves. `git.push(repo, branch, expected_local, expected_remote, session_id?)`: `expected_local`
   must equal the local tip at call time; `expected_remote` is required, a sha or an explicit `null`
   meaning the remote branch must not exist, and omission refuses as `invalid_params`; the push is
   `git push <remote> <expected_local>:refs/heads/<branch>
   --force-with-lease=refs/heads/<branch>:<expected_remote>` after a fast-forward check, so a remote
   that moves between the check and the push refuses at the server. `git.pr_review` submits its
   review with `commit_id = expected_head` after reading the head from the platform; `git.pr_merge`
   merges with the platform's match-head option, so a head that moves after the pre-check is refused
   by the platform itself. Every other `expected_*` value is a 40-hex sha; absent or `null` refuses.
   `git.branch.expected` stays optional.
2. **Commits by plumbing.** `git.commit` builds the commit from the khive tree with
   `hash-object -w --no-filters`, `mktree`, `commit-tree` and `update-ref`; no checkout, index or
   working tree is touched; a path the manifest omits is a deletion; `100644` and `100755` are the
   only modes. This replaces the Decision's detached-worktree materialization.
   **Amended 2026-09-10:** `git.commit` also accepts symlink mode `120000` through
   the shared `write_manifest_tree` writer, preserving the literal target blob;
   `git.checkout` retains its independent symlink refusal.
3. **Actor-only credentials (amends Amendment 1 item 1).** `git.commit`, `git.push`, `git.pr_open`,
   `git.pr_review` and `git.pr_merge` resolve the caller's `[git_write.actors]` row at every call; an
   actor without a row refuses with reason `actor_unmapped`; these verbs have no daemon fallback and
   `credential.source` takes only the value `actor`. Author name and email come only from that row;
   the params `author`, `actor` and `credential` refuse as `invalid_params`. The credential value is
   read through `[git_write] credential_resolver`, an argv template with an absolute program, no
   shell and `{ref}` as its only template argument (default: the platform keychain lookup by
   reference name), validated at startup; a resolver failure is `actor_unmapped`. The receipt carries
   `credential: {source: "actor", ref, platform_identity}`.
4. **No hooks, filters or configuration.** Every git invocation runs with
   `-c core.hooksPath=/dev/null -c core.fsmonitor=false -c commit.gpgsign=false
   -c credential.helper= -c core.sshCommand=/usr/bin/false`, `GIT_CONFIG_NOSYSTEM=1` and
   `GIT_CONFIG_GLOBAL=/dev/null`; object writes use `--no-filters` and reads use `cat-file`, so clean
   and smudge filters never run. Only `https` remotes are supported in this slice; another scheme
   refuses with reason `remote_scheme`.
5. **Repository and reviewer identity.** Before any platform write the CLI's reported slug and
   visibility must both equal the configured expectation for `repo`. Self-approval is refused at the
   platform login: the reviewer's login, read through its own credential, must differ from the pull
   request author's login, so two actors on one platform account refuse, and two actor rows naming
   the same credential reference refuse likewise. `git.pr_merge` requires an approved review on
   `expected_head` from a login other than the author, read from the platform before the merge call.
   The administrator flag needs the `git.pr_merge.admin` row and is never passed for a fork.
6. **Dispositions.** Every receipt carries `disposition: not_committed | committed | unknown`. A
   mutation writes its receipt row as `unknown` before the effect and updates it to `committed` or
   `not_committed` afterwards; a lost reply or a failed audit append leaves `unknown` or `committed`
   in the durable row, never a refusal, and a caller never retries a mutation. `git.reconcile(receipt)`
   never repeats a mutation. It can settle an `unknown` local ref receipt from its reflog marker,
   a push receipt from its marker and remote SHA, and a PR merge receipt from the platform's merged
   state and head SHA. `git.pr_open` and `git.pr_review` have no receipt-specific platform marker:
   reconciliation returns their caller-owned receipt with `unknown` unchanged, without resolving
   credentials or reading the platform. Neither absence nor a later matching PR or review proves
   the original write's disposition; a caller does not retry it.
7. **Receipts.** `git.receipts(repo?, session_id?, limit, offset)` returns `{receipts, next_offset}`
   scoped to the calling actor; an `actor` filter naming another actor refuses. A receipt carries
   `id`, `namespace`, `actor`, `session_id`, `verb`, `repo`, `inputs`, `gate: {decision, source:
   "git_write.allowed", id}` (the allow-list entry index, or `deny:<reason>`), `policy: {decision,
   source, id}` (null when the gate denied, because `tool.check` was never called), `fork_policy` on a
   cross-repository pull request, `credential`, `timing: {started_at, finished_at}`, `disposition`,
   `result` and `reason`. `git.gates(repo)` lists the effective allow-list rows with those ids. No
   receipt, error or table row carries a credential value.
8. **Trees and diffs.** `git.checkout(repo, ref)` returns `{commit, tree}` from `rev-parse`,
   `ls-tree -r` and bounded `cat-file --batch` blob reads, falling back to `cat-file blob` for
   exceptional object responses; symlink and submodule entries refuse. Each blob is hashed first and
   written only when the store does not already hold it (2026-11-23), so a checkout does not refresh
   the publish grace ([ADR-111](ADR-111-blob-store.md) §8) of an object the store already held.
   `git.diff(repo, input_kind,
   base, head)` with `input_kind` `commits` or `trees` runs `git diff-tree -p
   --no-ext-diff --no-textconv --no-color --no-renames <base> <head>` and `--numstat` for
   `summary: {files, additions, deletions}`; tree inputs are written to a scratch repository with
   `mktree` first. The receipt's `inputs` are exactly `{input_kind, base, head}`.
9. **Test-only faults.** `[git_write] contract_faults = true` refuses at startup unless the binary was
   built with the `contract-faults` feature, and the refusal is named in the startup log.
10. **Operator read (Proposed).** A policy-gated `git.receipts.all` for an operator actor enters as
    Proposed so the audit ledger has a verb; the driver's tests do not require it.

Acceptance arms added: 13 an existing ref refuses `git.branch` with nothing written; 14 a moved
parent refuses `git.commit` before any ref moves, and a committed tree equals its manifest with the
index and working tree unchanged; 15 `author`, `actor` and `credential` params refuse, and an
unmapped actor refuses with no daemon credential read; 16 hostile hooks, filters and configuration
leave no marker and the committed bytes are exact; 17 a moved local tip, a moved remote tip, and a
remote moved at the ref-move seam each refuse with both ref sets unchanged; 18 `force`,
`force_with_lease` and `refspec` in every form refuse; 19 an omitted `expected_remote` refuses with
no effect, an explicit `null` creates only an absent remote branch, and an explicit `null` against an
existing rival head preserves the rival; 20 a slug or visibility mismatch refuses `git.pr_open`; 21
approval by the author's login or by a second actor on the same platform account refuses, and a
review binds `commit_id` to `expected_head`; 22 a head moved before or after the check refuses the
merge, and `ask`, `deny`, an expired grant, a foreign grant, a wrong scope and a missing review each
refuse; 23 a lost reply after a committed push or merge leaves a `committed` or `unknown` row with
exactly one native call, and `git.reconcile` settles it to `committed`; 24 receipts page by
`session_id`, a foreign `actor` filter refuses, and a planted decoy credential value is absent from
every reply, receipt, table row and raw record; 25 the resolver is read exactly once per mutation
and returns the rotated value; 26 a gate deny records no `tool.check` call and a null policy, while a
gate allow records exactly one call with the policy id.

## Amendment 3 (2026-09-08): credential selection bound to the resolved caller, fork merges recorded

Adopted after the review that followed the first exec implementation, which read this record beside
it. Item 1 makes Amendment 2 item 3 exact; item 2 records an argument rather than a change.

1. **The actor is the identity the runtime resolved, never a value the call carries.** The
   `[git_write.actors]` row that selects a credential is looked up by the actor label the runtime
   resolved for the request before the handler ran (ADR-096: the peer's declared identity on the
   daemon socket, or the configured actor of an in-process dispatch), which is the label the receipt
   records as `actor`. No request parameter, no environment variable read by the handler and no
   repository configuration takes part in that lookup; the `actor`, `author` and `credential` params
   refuse (Amendment 2 item 3) so that a caller cannot name a row. A contract fixture therefore binds
   an identity by running a process as that actor, not by passing a field. Two processes with the
   same resolved label share the row, which is a trust decision the deployment takes in
   configuration.
2. **Fork merges (recorded argument).** The review asked that a merge of a cross-repository pull
   request require a human decision. The policy row `git.pr_merge.fork` is that decision: a person
   writes it, it names the actor, and without it every fork merge refuses (Amendment 1 item 3). A
   per-call prompt is not available to a daemon with no console, and the row leaves the person in
   the loop and the decision in the audit. No rule changes.

Acceptance arms added: 27 two processes resolved as different actors get different credential
references for the same call, a process whose resolved actor has no row refuses `actor_unmapped`
while the same call from a mapped actor proceeds (control), and the receipt's `actor` equals the
resolved label in every case.

## Amendment 4 (2026-09-08): symbolic refs, reconcile evidence, the tool pack at call time, gates on reads

Adopted during the first implementation of the local slice, from findings the implementer read off
the source before running anything. Each item records a ruling already given; nothing above is
withdrawn.

1. **Symbolic refs.** Every `update-ref` compare-and-swap runs with `--no-deref`, so the compare and
   the move apply to the named ref itself; a branch ref observed as symbolic refuses before any move
   with reason `ref_symbolic`. The expected-old semantics of Amendment 2 item 1 are unchanged.
2. **Reconcile evidence.** Every ref move runs `update-ref --create-reflog -m
   khive-receipt:<receipt-id>`. `git.reconcile` settles an `unknown` row to `committed` only when the
   reflog of the moved ref carries the marker for that receipt together with the new sha. Equality of
   the current head with the intended sha never settles anything, because a rival can install the
   same sha (a deterministic commit, a concurrent create), and a pruned or absent reflog leaves
   `unknown`.
3. **The tool pack at call time.** The git pack keeps its kg dependency for the legacy verbs. The
   verbs of this record require the tool pack when called and, when its tables are absent, fail
   closed after the gate evaluated, with reason `policy_unavailable` and receipt
   `policy: {decision: "deny", source: "policy_unavailable", id: null}`, so `policy` is null exactly
   when the gate denied (Amendment 2 item 7). A boot-time dependency is a later decision.
4. **Gates on reads, and `git.branch` without a credential.** `git.checkout`, `git.diff` and
   `git.gates` gate on a repo-only match of the allow-list, and `gate.id` is the lowest matching entry
   index; `git.reconcile` gates on the repo stored in the receipt; `git.receipts` is an audit read
   scoped to the calling actor, is not filtered by the current allow-list (removing a row never hides
   history) and writes no receipt of its own, as `git.gates` writes none. `git.branch` takes no
   credential and no actor row; its receipt carries `credential: null`.
5. **Daemon fingerprint.** The daemon's configuration fingerprint covers the whole `[git_write]`
   section (allowed rows, actors, resolver, faults), so any change to it retires the running daemon.

Acceptance arms added: 28 a branch ref made symbolic refuses `git.branch` and `git.commit` with
`ref_symbolic` and nothing moves, while the same call on a plain ref proceeds (control); 29 a receipt
left `unknown` after a rival installed the intended sha stays `unknown` under `git.reconcile`, and
one whose reflog carries its marker settles to `committed`; 30 with the tool pack absent,
`git.commit` with a tree refuses `policy_unavailable` with the gate decision recorded, while the
legacy `git.commit` with `paths` still runs.

## Amendment 5 (2026-09-08): reconcile needs the marker and the ref, policy through the registry

Adopted the same day as Amendment 4, from two further source readings by the implementer. Item 1
tightens Amendment 4 item 2; item 2 fixes the mechanism behind Amendment 4 item 3.

1. **The marker is necessary, not sufficient.** Git's files backend appends the reflog entry before
   it installs the ref, and a failed install does not remove the entry, so a process lost between the
   two leaves the marker with no ref move. `git.reconcile` settles an `unknown` row to `committed`
   only when both hold: the reflog of the ref carries `khive-receipt:<receipt-id>` with the new sha,
   and that sha is the current head of the ref or an ancestor of it. A marker without the ref
   installed, and a head equal to the sha without the marker, both leave `unknown`. No claim of
   crash atomicity is made anywhere in help or receipts.
2. **Policy through the registry.** Pack backends may differ (ADR-028), so a decision read through
   the git pack's own backend handle could see stale tool rows. The verbs of this record obtain their
   policy decision through the registry dispatch of `tool.check`, carrying the caller's identity and
   namespace, never by reading the tool tables directly; the decision is taken before any write
   begins and no writer or lock is held across the dispatch. A failed or absent dispatch is the
   receipted `policy_unavailable` of Amendment 4 item 3.

Acceptance arms added: 31 a hand-appended reflog entry carrying a receipt's marker while the ref
still points elsewhere leaves that receipt `unknown` under `git.reconcile`, and the same marker with
the ref advanced past the sha settles to `committed`; 32 with the git and tool packs on different
backends and a stale allow row planted in the git backend beside a deny row in the tool backend, the
verb refuses with the tool pack's decision and id.

## Amendment 6 (2026-09-08): the remote marker after acknowledgement, `reflog write`, match-head merge, recorded scope, repository configuration, published schema

Adopted from the second implementation slice (push with exact compares, pull-request verbs, fork
rows, the pack schema table). Nothing above is withdrawn; items 1 and 2 tighten Amendment 4 item 2
and Amendment 5 item 1 for the remote case, items 3 to 6 record decisions the slice needed and the
Decision left open.

1. **The remote marker is written after acknowledgement and exact readback.** For `git.push` the
   local marker is appended only after the remote has acknowledged the push and a readback of the
   remote ref returns exactly the pushed sha. A reply lost before the acknowledgement leaves the
   receipt `unknown` with no marker, and `git.reconcile`'s remote arm settles an `unknown` push to
   `committed` only when both hold: the remote ref reads back at the pushed sha, and the marker is
   present; either alone leaves `unknown`. The preflight compares are exact (Amendment 2): the local
   branch head must equal `expected_local`, the remote ref must equal `expected_remote`, and the
   remote must not already equal the candidate, which refuses as `already_at_target` with a receipt
   and no remote effect, so a push that would move nothing is a refusal, never a silent success.
2. **The marker mechanism is `reflog write`, not a ref update.** `update-ref` with identical old and
   new shas appends no reflog entry (measured on the host Git during the slice), and after a push the
   local ref does not move, so the marker is written with
   `git reflog write refs/heads/<branch> <sha> <sha> khive-receipt:<receipt-id>`, which changes no ref,
   index or worktree. A capability probe runs before the resolver and before any network use: a Git
   that does not advertise `reflog write` refuses the push before any remote effect, with a receipt
   naming the Git version and the missing capability, in the toolchain-identity refusal shape the pack
   already uses. No compatibility with older Git is claimed from source; the receipt is the claim.
3. **Merge by match-head compare-and-set, no administrator bypass.** `git.pr_merge` merges through
   the platform's REST endpoint `PUT /repos/{slug}/pulls/{number}/merge` with `sha` set to
   `expected_head`, so a head that moves between the verb's own check and the platform call is
   refused by the platform; the refusal is receipted with disposition `not_committed` and nothing is
   retried. The administrator bypass is not requested by this slice even where a `git.pr_merge.admin`
   row allows it; a later slice that needs the bypass re-states the arm. Self-approval is refused
   before the platform call both for the actor that opened the pull request and for a different actor
   whose credential row resolves to the same platform login, read from the platform. The same pre-check,
   on `git.pr_review(approve)` and on `git.pr_merge`'s required-review read, also refuses when the
   reviewer's platform login equals the login that last pushed `expected_head`, because the platform's
   last-push rule disqualifies exactly that approval and a merge that relies on it strands. That login
   is read from the pack's own ledger, never inferred: it is the platform login on the newest `git.push`
   receipt whose acknowledged head equals `expected_head`; a commit's author or committer, a workflow's
   triggering actor and the platform's events feed do not name the pusher of a ref. With no such receipt
   the pre-check refuses nothing and the receipt records `last_pusher` as unknown with reason
   `no_push_receipt`. Independently, `git.pr_merge`'s required-review read takes the platform's own
   review decision: the pull request's `reviewDecision` must read `APPROVED`, never a count of approving
   reviews, so an approval the platform has disqualified under its last-push rule (an approving review
   under `REVIEW_REQUIRED`) is refused before the merge call even when the push happened outside the
   pack.
4. **Grant scope is recorded, not evaluated.** The tool policy decision matches actor, tool pattern and
   expiry; a grant's `scope` is free text that stays on the grant row, and the receipt cites that row by
   its grant id beside the policy decision and its source, without copying the scope. A grant whose
   tool pattern does not match the verb refuses in the same receipt shape as no grant; no
   repository-scoped authorization is derived from the scope text.
5. **Repository configuration.** The expectation a pull-request verb asserts before any platform
   write comes from `[git_write.repositories."<absolute repository path>"]` with `remote`, `slug` and
   `visibility`; at call time the key must match an ADR-108 allow-list row or the call refuses. A
   repository without a row is refused by the pull-request verbs, never guessed from the remote.
6. **The schema table is published through a runtime hook.** The pack publishes an input schema for
   every git verb through a defaulted runtime hook, `input_schema(verb)` returning the table when the
   pack has one; `help` and the MCP tool list read it, and a pack without a table keeps the parameter
   rendering it has today. No handler definition shape changes.

Acceptance arms added: 33 a push whose remote already equals the candidate refuses `already_at_target`
with a receipt, no marker and no remote effect; 34 a transport cut after the send and before the
acknowledgement leaves the receipt `unknown` with no marker, and `git.reconcile` settles it only when
both the remote readback and the marker hold; 35 `update-ref` with identical shas appends no reflog
entry while `reflog write` does, the control behind item 2; 36 a simulated Git without `reflog write`
refuses before the resolver and the network with the version and the capability in the receipt; 37 a
second actor whose credential resolves to the author's platform login is refused approval before the
platform call; 38 a merge whose head moved between the check and the platform call is refused by the
platform as `not_committed` and not retried; 39 a repository key absent from the allow-list refuses at
call time; 40 `help` on every git verb returns the schema table and a pack without one keeps its
parameter rendering; 41 an approval by the login on the newest `git.push` receipt for `expected_head` is refused before
the platform call citing that receipt; a head with no push receipt takes the approval and records
`last_pusher` unknown; a merge whose `reviewDecision` reads other than `APPROVED` is refused before the
merge call; an approval by a third login under `reviewDecision` `APPROVED` proceeds (control). Mutation controls stated before they ran and both failed at their effects:
removing the preflight together with the remote comparison overwrote a rival bare ref with the
candidate; removing only the platform-login check let an alias actor submit an approval as the author
account.

Corrected the same day, after the slice read the record against its implementation: item 3 names the
source of the last pusher (the pack's push receipts, and the platform's own review decision at merge)
where the first text named a workflow's triggering actor, which is not the pusher; item 4 places the
scope on the grant row the receipt cites, where the first text said the receipt carried it; arm 41
follows item 3.

## Amendment 7 (2026-09-09): merge dispatch refusals per repository

Adopted from a caller's reading of the `git.pr_merge` help against the rule its operators hold for
merges: the account that opened a pull request and the account that last pushed its head do not
perform the merge. Amendment 6 item 5 stands; this adds one optional field to the repository row.

1. **`merge_refusals` on the repository row.** `[git_write.repositories."<path>"]` may list
   `merge_refusals = ["opener", "last_pusher"]`, each entry at most once; any other entry or a
   repeated one fails configuration validation. The list is empty by default, and an empty list
   changes nothing.
2. **`opener`.** `git.pr_merge` is refused with reason `merge_by_opener` when the dispatching actor's
   platform login equals the pull request author's login (evidence `platform_login`), or when this
   namespace holds a committed `git.pr_open` receipt for that number by the dispatching actor or by
   its credential reference (evidence `pr_open_receipt`): the same two readings that refuse a
   self-approval on `git.pr_review`.
3. **`last_pusher`.** `git.pr_merge` is refused with reason `merge_by_last_pusher` when the
   dispatching actor's platform login equals the login on the newest `git.push` receipt whose
   acknowledged head equals `expected_head` (Amendment 6 item 3); with no such receipt the entry
   refuses nothing and `last_pusher` stays unknown on the receipt.
4. **Order and receipt.** Both refusals run after the fork policy and the last-pusher read and before
   the review-decision read and the merge call, so a refused merge writes nothing to the platform.
   The receipt carries `result.merge_refusal: {name, source: "git_write.repositories.merge_refusals",
   evidence}` beside `last_pusher`; a permitted merge carries no `merge_refusal`.

Acceptance arm added: 42 with both entries listed, a merge dispatched by the opening actor, by a
second actor on the opener's platform account, and by the last pusher of `expected_head` each refuse
before any platform write with the named reason and evidence on the receipt, and a merge dispatched by
the approving login that is neither the opener nor the last pusher proceeds (control). Mutation
controls, stated before they ran: removing either entry's check alone lets its refusal arm merge.

## Amendment 8 (2026-09-09): reading a repository, and creating one the operator already listed

Adopted from a reading of a real caller rather than from the ADR alone. A client with no filesystem
hands can commit, branch, push and open a pull request through this pack, but it still shells out to
git for the four things it needs before any of that: what changed, what happened, where the head is,
and, once, making the repository at all. Those four are the whole remaining shell dependency, so
they enter here. Nothing above is withdrawn.

1. **`git.status(repo, untracked?, limit?)`.** Porcelain v2, NUL-separated, renames off. Returns
   `branch`, a bounded `entries` page, `total`, `truncated` and `clean`. `untracked` is `no`,
   `normal` (default) or `all`; `limit` is 1 through 5000, default 1000. `total` counts every entry
   git reported and is never capped, so `clean` is a claim about the whole repository even when the
   page was truncated; a capped page that reported `clean` would be a fabricated negative, which is
   the reason the two fields are separate. The record separator is NUL because a path may hold a
   space, a newline or a non-ASCII character, and whitespace splitting silently produces a wrong
   answer rather than an error. Renames are disabled, and a `2` record refuses rather than
   attributing the following record's path to it, so re-enabling detection later cannot fail quietly.
2. **The head read is a field, not a verb.** Porcelain v2's `--branch` headers already carry the
   commit and the branch, so `git.status` answers the head read and no `git.head` is minted. The two
   sentinels are normalized: `branch.head` is `null` on a detached head and `branch.oid` is `null` on
   an unborn branch, rather than the literal `(detached)` and `(initial)`. A caller therefore reads
   an absent branch as absent instead of having to know the sentinel, and a detached head is not an
   error, because the underlying `symbolic-ref` fails there by design.
3. **`git.log(repo, ref?, limit?, path?)`.** A bounded page from one resolved ref, newest first;
   `ref` defaults to `HEAD`, `limit` is 1 through 500 default 100. Per commit: `sha`, `author_name`,
   `author_email`, `authored_at`, `committed_at`, `subject`. Fields are newline-separated inside a
   NUL-separated record, which is unambiguous because none of them can contain a newline. `path` is
   passed under `--literal-pathspecs`, so a caller-supplied path is never read as a glob or as a
   magic pathspec; a file actually named `*.txt` filters to itself.
4. **Both reads are gated, and neither writes a receipt.** They take the repo-only allowlist match
   and `tool.check` in that order, with `gate.id` the lowest matching entry index, exactly as
   `git.gates` does under Amendment 4 item 4. They take no credential and no actor row. The
   allowlist is consulted first, so a call against a repository outside it refuses without any
   policy row existing. `git.status` inherits `GIT_OPTIONAL_LOCKS=0` from the hardened environment,
   so it refreshes nothing and takes no index lock: the index is byte-identical across the call, and
   Amendment 1's arm 12 stays usable as a control.
5. **`git.init(repo, branch?)` initializes; it never creates the path.** The target must exist, must
   be a directory, and must not already hold a repository. It is subject to the same allowlist as
   every write, which is what decides where a repository may appear: the operator creates the
   directory and lists it, and this verb turns it into a repository. It is not given a
   non-canonicalizing matcher, so it cannot reach a path the allowlist could not already name.
   `--template=` is passed, so a repository this pack creates inherits no sample hooks and item 4 of
   Amendment 2 is true of it from birth. A target that already holds a repository refuses
   `already_initialized` rather than reinitializing, because git would rewrite configuration in
   place and the caller would read success. `branch` defaults to `main` and is validated as a ref
   name. Being a write, it takes a receipt; the two reads do not.

Acceptance arms added: 43 `git.status` entries equal the native porcelain v2 records for the same
repository, and the index file is byte-identical before and after; 44 with the page capped below the
number of changes, `entries` is the cap, `total` is the full count, `truncated` is true and `clean`
is false; 45 a path holding a space, a newline and a non-ASCII character round-trips as one entry
with its exact name; 46 a detached head reports `branch.head` null beside a real `branch.oid`, and
an attached head reports its name (control); 47 `git.log` shas equal `git rev-list -n <limit>` for
the same ref, a `limit` of 0, 501, a string or null refuses `invalid_params`, and a `path` of
`*.txt` returns only the commit touching the file literally so named; 48 both reads refuse
`repo_not_allowlisted` off the allowlist with no policy row present and `policy_denied` under a deny
decision, the receipt count is unchanged across all four refusals, and the same calls succeed under
an allow decision (control); 49 `git.init` on an allowlisted empty directory creates the repository
with the named initial branch, leaves no sample hooks, and writes exactly one receipt, while the
same call against a live repository refuses `already_initialized` with HEAD and `.git/config`
byte-identical afterwards, and against an unlisted directory refuses `repo_not_allowlisted` with no
repository created.

Recorded with the arms: the pack's schema census test enumerated its verbs from a list typed in the
test, under a name promising it covered all of them, so it would have passed while two verbs behind.
It now derives the population from the handler table and asserts that table is non-empty, which is
the shape any census here should take.

Two additions, from gating this amendment rather than from writing it.

6. **A verb's input schema is part of registering it.** `input_schema.json` is what the request
   surface validates against, and a verb absent from it dispatches with no boundary check and no
   `additionalProperties: false`. The schema census therefore derives its verb list from
   `GIT_HANDLERS` rather than from a list typed in the test: the hand-kept list of twelve passed
   while three verbs shipped with no schema at all, which is exactly the failure the census's name
   promises to catch. Arm 50: every name in `GIT_HANDLERS` has a schema whose type is `object` and
   whose `additionalProperties` is false, with the table asserted non-empty in the same pass.

7. **A policy control runs before the deny, never after.** Tool policies are append-only rows and a
   deny is not reversible by a later allow, so a refusal arm whose positive control follows its deny
   arm cannot pass on a healthy pack. Arm 49's control now runs first: the same repo and the same
   call shape succeed while the decision is allow, then the deny arm refuses, then the receipt count
   is compared across both.

8. **A new public Assertive verb is unclassified until someone reviews its side effects.** The
   runtime keeps a cross-pack census that scans every pack's live vocabulary for public Assertive
   handlers and requires each one to appear exactly once either on the admission-degrade-safe
   allowlist or on the known-incidental-writer denylist, so a verb added without that review fails
   the census rather than inheriting a default. `git.status` and `git.log` take the same shape
   `git.gates` established: allowlist match, policy decision, read, no credential and no receipt.
   Both are therefore admission-degrade-safe and are listed under the `git` pack beside
   `git.receipts` and `git.gates`. `git.init` is Commissive and writes a receipt, so the census
   does not reach it.

## Amendment 9 (2026-09-10): explicitly local push targets

Amends Amendment 2 items 3–4 for push targets only, implementing issue #2508.
A repository mapping with `slug = ""` explicitly opts into a local remote: `remote`
is an absolute POSIX path or an authority-free `file:///absolute/path` URL, and
`visibility` remains one of `public`, `private`, `internal`. Relative paths,
file URLs with a host, double-leading-slash paths, control characters and other
schemes (including `ssh://`) refuse `remote_scheme`. File-URL paths are percent-decoded
before these checks; malformed escapes or decoded non-UTF-8 paths also refuse.
Encoded spaces remain supported, and ordinary absolute paths keep literal percent signs.
A local path with a nonempty
slug also refuses; HTTPS retains its owner/name slug and existing validation.

```toml
[git_write.repositories."/abs/checkout"]
remote = "file:///abs/remote.git"
slug = ""
visibility = "private"
```

`git.push` on this mapping takes the same allowlist, tool policy, exact local and
remote comparisons, fast-forward proof, server-side lease, readback and acknowledged
push marker as HTTPS. It resolves neither an actor row nor a credential, including
when an actor row exists, and its receipt records `credential: {"source":"none"}`.
Its Git transport enables file access only for the explicit local path, disables
HTTPS for that operation and injects no authorization header. HTTPS credential
resolution is unchanged. `git.reconcile` reads a local push target without a
credential and still needs both the receipt marker and the exact remote SHA.

`git.pr_open`, `git.pr_review`, and `git.pr_merge` on a local mapping refuse
`remote_scheme` before resolving credentials or reading platform/review state.
Reconciliation of a platform merge against a local mapping also refuses
`remote_scheme`. No local platform behavior is synthesized.

`git.gates` preserves its existing allowlist rows and adds `target` with `kind`
(`local` or `platform`), `remote`, `slug`, and `visibility`. An absent mapping
returns `target: null`; an invalid or ambiguous mapping returns
`target: {kind: "unavailable", reason}` without echoing the invalid remote.

Acceptance arms: a production-transport push to a temporary bare `file:///` target
succeeds with credential source `none` and an independently read remote SHA;
absolute-path and unmapped-actor controls also succeed; stale expected-remote and
divergent-head pushes refuse without moving refs; local PR verbs refuse before a
credential read; gates distinguish local and HTTPS mappings in one configuration;
unknown schemes and local targets lacking the empty slug refuse; reconciliation
requires the marker and exact remote SHA. Mutation expectation: restoring the
HTTPS-only scheme check makes the successful local-file push arm fail.

## Amendment 10 (2026-09-10): the order the remote path refuses in, and the table each refusal read

Amends Amendment 2 item 3, which names `git.commit` and `git.push` in one sentence and says an actor
without a row refuses `actor_unmapped`. The two verbs cannot answer identically, and issue #2549
records a configuration where they do not.

1. **The remote path resolves the repository mapping first.** `git.push`, `git.pr_open`,
   `git.pr_review` and `git.pr_merge` resolve `[git_write.repositories."<absolute path>"]` before any
   credential exists to resolve, so a call against a path with no row refuses `repository_unmapped`
   whatever the actor's state. `git.commit` has no mapping to consult and reaches the actor check
   first. Amendment 2 item 3 continues to govern what the actor check does; it does not govern which
   check runs first, and this item states that order rather than leaving it to be read off the code.

2. **A refusal names the table it read.** The wire values `repository_unmapped` and `actor_unmapped`
   are unchanged, because callers key contract arms on them. The receipt gains
   `refusal: {table, key}` on both: `git_write.repositories` with the absolute path that was not
   found, and `git_write.actors` with the actor label that was not found. This is what separates
   the two tables for a reader who has one of them configured correctly. `[[git_write.allowed]]` is
   a third table, consulted by the gate, and a gate refusal already carries its own source.

   `table` and `key` name what was **consulted**, not what was missing, because `actor_unmapped`
   covers two different states: no row for the label, and a row whose `credential_resolver` failed.
   A third field separates them, `cause: "absent" | "resolver"`, and both carry
   `table: "git_write.actors"` with the label as `key`. The resolver case names the row it did find
   and says the resolution failed; it never reads as "not found" about a label that was found. The
   resolver's own output is not on the receipt, for the reason Amendment 2 item 3 already gives.

3. **Why this is worth a receipt field.** An arm written to prove that a missing actor credential
   never falls back to the daemon's credential passes on the remote path without reaching credential
   resolution at all, when the repositories row is absent. The refusal reason alone cannot tell that
   arm's author what happened, because `repository_unmapped` reads as a statement about the
   allowlist, which is the table such a configuration usually does have. Naming the table on the
   receipt makes the difference visible from the artifact the caller already reads.

Acceptance arms: with a repositories row present and the actor row removed, `git.push` refuses
`actor_unmapped` carrying `refusal: {table: "git_write.actors", key: <label>}`, and `git.commit`
refuses the same reason and table; with the repositories row absent and the actor row present,
`git.push` refuses `repository_unmapped` carrying `refusal: {table: "git_write.repositories", key:
<absolute path>}` while `git.commit` still succeeds; with both absent, `git.push` refuses
`repository_unmapped` and names the repositories table, which is the ordering item 1 states. With
the actor row present and its `credential_resolver` failing, `git.push` refuses `actor_unmapped`
carrying `refusal: {table: "git_write.actors", key: <label>, cause: "resolver"}`, and the
row-absent arms above carry `cause: "absent"`, which is the arm that pins the two states apart. A local
mapping under Amendment 9 resolves no actor row and is unaffected by items 1 and 2 beyond the
repository lookup itself. Mutation expectation: swapping the two resolutions on the remote path
turns the both-absent arm red without touching any other arm.

## Amendment 11 (2026-09-11): moving a ref to a commit that already exists

**Status**: Accepted (2026-09-25, implemented by `git.update_ref`).

### The gap

`local_git::update_branch` is already a compare-and-swap ref update: it validates both object ids,
refuses a symbolic target with `ref_symbolic`, and runs `update-ref --no-deref --create-reflog` with
the expected old value. Both of its callers fix one side of it. `create_branch_ref` is
`update_branch` with `expected` pinned to the zero oid, so `git.branch` can only create. `git.commit`
passes a sha it has just minted from a manifest tree, so the new value is always a commit that did
not exist a moment ago. `git.branch`'s own `expected` parameter does not close the gap either: it is
compared against the resolution of `from`, the source commit, not against the destination ref's
current value.

So no verb in the pack points an existing ref at an already-existing commit, and the primitive that
would do it safely is already written and tested.

A consumer reaches this the moment a result is published: the commit was made elsewhere, on another
branch or in another run, and what remains is to move a ref to it if and only if that is a
fast-forward. Against a local git that is two commands, `merge-base --is-ancestor` and then
`update-ref`, and between them the ref can move. The swap does catch the move, but it catches it by
refusing on the value it was told to expect, while the ancestry question was answered about a pair
that no longer holds. Both questions have to be answered inside one operation, which is why this is
one verb and not a documented pair of existing ones.

### A11.1 `git.update_ref`

```
git.update_ref(repo, branch, to, expected, require_fast_forward?, reason?)
    -> {repo, ref, from, to, fast_forward, receipt_id}
```

- `expected` is required, 40 lowercase hex, and an explicit null is refused with `invalid_params`.
  This is the contract `git.commit`'s `expected_head` already states, and it is the whole safety
  property of the verb: a verb that moves a ref never accepts "whatever is there now".
- `to` must already resolve, in this repository, to an object of type commit. A ref name, a tag, a
  tree or an unknown id is `invalid_params`; the zero oid is refused, since deleting a ref is not
  this verb.
- `require_fast_forward` defaults to `true`. The ancestry test runs on the resolved object ids inside
  the same operation and under the same repository write lock the swap takes, so its answer cannot
  have expired when the swap runs. It is not new machinery: `operation_recorded` in the same file
  already shells `merge-base --is-ancestor` against resolved oids. A move that is not a fast-forward
  under the default refuses `non_fast_forward`, the value the push path already uses for the same
  question.
- `fast_forward` is returned as a field rather than left for the caller to infer, so a caller that
  deliberately passed `require_fast_forward: false` still records which kind of move it made.
- `from` is returned beside `to`, because a receipt naming only the destination cannot be reconciled
  against the repository afterwards.
- A destination that is not at `expected` refuses `expected_head_mismatch`, the value `git.commit`
  uses for the same mismatch; a symbolic destination keeps `ref_symbolic`.
- `reason` is a free-text operator note recorded on the receipt. It is not the reflog marker, which
  stays the receipt id.
- The `[git_write]` allow-list, the branch allow-list within it, and the Gate apply exactly as they do
  to the other write verbs. `tool.check` is consulted on `git.update_ref` before the repository is
  touched, as Amendment 4 requires of every write verb.
- The receipt settles the way `git.branch` and `git.commit` receipts settle. `update_branch_sync`
  writes the marker through `update-ref` for a ref move. When `to` equals the current head, Git
  suppresses that reflog entry, so a successful compare-and-swap is followed by an explicit
  `reflog write` marker with identical old and new shas. `reflog write` is a newer Git capability
  (available on the 2.55 host used here, absent from Ubuntu 24.04's 2.43); the unchanged-head
  path probes for it before the compare-and-swap and refuses `unsupported_toolchain` when absent,
  with a receipt naming `toolchain.missing_capability = "reflog write"`. `git.reconcile`'s `operation_recorded`
  path then works unchanged for both cases once this verb is added to the two-verb match that
  guards it. That match is the one place where forgetting this verb fails silently rather than
  loudly.

### Acceptance

1. **The move.** A ref at A, a commit B that already exists with A as an ancestor, `expected: A` and
   `to: B`: the ref reads B afterwards, the result carries `from: A`, `to: B`, `fast_forward: true`,
   and `git.reconcile` finds the operation by its marker. Control: the same call against a ref that
   has moved to C in between refuses `expected_head_mismatch` and the ref still reads C.
2. **Ancestry inside the operation.** B not a descendant of A refuses `non_fast_forward` with nothing
   written; the same call with `require_fast_forward: false` commits and returns
   `fast_forward: false`. The two arms differ only in that field.
3. **`expected` is not optional.** Omitted, null, short, upper-case and non-hex each refuse
   `invalid_params` before the repository is read.
4. **`to` must be a commit.** A branch name, a tag name, a tree id, an unknown id and the zero oid
   each refuse `invalid_params`.
5. **Symbolic destination.** A symref installed at the destination refuses `ref_symbolic` and no ref
   moves, including the symref's own target.
6. **Gate and policy.** With `git.update_ref` absent from the use policy the call refuses
   `policy_denied` with no ref movement; with the repository absent from the allow-list it refuses on
   the gate, and the refusal carries the table it read as Amendment 10 requires.
7. **The verb census.** The public verb count is a hard-coded number in several places, the binary
   smoke test among them. The count moves with this verb or the change is not complete.

Mutation expectation: replacing the in-operation ancestry test with one run before the lock leaves
every arm above green, because none of them race. The arm that proves the test is inside is arm 1's
control read at the ref store rather than from the result, paired with a fixture that moves the ref
between the ancestry answer and the swap; state that arm before running it, since a passing suite
without it says nothing about the property the verb exists for.

Not in scope: deleting a ref, moving a tag, moving `HEAD`, and any ref outside `refs/heads/`.

## Amendment 12 (2026-09-11): the git program the write surface runs is configuration

The write surface spawns `git` by name and lets the process PATH resolve it. That is a decision
nobody made, and it shows up in three places.

**Operational.** `git.push` refuses `unsupported_toolchain` when the git it resolves does not
advertise `reflog write`, which Amendment 6 requires. A host can carry two gits, an older one
earlier on PATH and a newer one further down, and the write verbs are then unusable on a machine
that has a perfectly good git installed. The only remedies available today are to change the
environment of a long-lived daemon, which is a heavy and poorly audited act, or to drop the
capability the marker depends on.

**Testing.** The only way to reach the `unsupported_toolchain` arm is to replace the process PATH,
because the program is resolved by name at spawn. Process environment is global to a test binary,
so that case interferes with every other case in it that spawns git. Issue #2589 records this in
the remote test binary and #2515 recorded it in another.

**Contract.** The receipt already names `toolchain.git_version` and `toolchain.missing_capability`,
so the surface already treats _which_ git ran as part of the record. It is not part of the
configuration, so the record names something the operator cannot set.

1. **`[git_write]` gains an optional `program`.** Its value is an absolute path to the git
   executable the write surface runs.

   ```toml
   [git_write]
   program = "/opt/homebrew/bin/git"
   ```

   A bare name is refused: it would reintroduce the PATH question this amendment exists to remove.
   The program is never caller-supplied. No verb parameter selects it, the only input is
   configuration, and every argv-hardening rule in ADR-108 and its amendments is unchanged.

2. **Validated at config load, fail-closed.** `KhiveConfig::validate` refuses startup when
   `program` is set and is not absolute, does not exist, or is not executable. Three distinct
   refusals, each naming `git_write.program` and which of the three conditions failed. A configured
   program that fails validation never falls back to PATH; a surface that silently falls back when
   its configured program is wrong is the failure this amendment is written against.

3. **Default unchanged.** With no `program`, the surface resolves `git` exactly as today, so no
   existing deployment changes behaviour.

4. **Recorded.** Where the receipt names `toolchain.git_version` it also names the program that
   answered, so a reader can tell a host default from a configured one.

5. **What this does not do.** It does not make the `reflog write` capability optional: a
   configured program lacking it refuses exactly as an unconfigured one does, with the same reason
   and the same receipt fields. It does not add a per-repository or per-actor program. It does not
   change what any verb refuses.

Acceptance arms:

1. With no `program`, every existing arm passes unchanged and the resolved program is the one PATH
   gives. Control: the same suite on a host carrying two gits on PATH resolves the first.
2. `program` set to an absolute path to a git that advertises the capability: `git.push` succeeds on
   a host whose PATH-first git does not. This is the arm the operational problem is about and the
   one that cannot be faked, because the host has both binaries.
3. `program` set to a wrapper that answers `--version` with an old version and refuses `reflog -h`:
   `git.push` refuses `unsupported_toolchain`, the receipt names that version, and **the test
   modifies no process environment**. This arm replaces the PATH mutation issue #2589 is about, and
   moving that existing case onto this seam is part of the change rather than a follow-up.
4. `program` not absolute, absent, or not executable: startup refuses naming `git_write.program` and
   the reason. Three separate arms, since three different mistakes produce them.
5. A caller parameter named `program` is rejected as an unknown field by every git verb taking a
   repository, which is the control that keeps the input surface where this amendment puts it.

Mutation expectation, stated before running: making the validator accept a relative path turns arm 4
red and leaves arms 1 through 3 green. That separation is the reason the validation is specified
apart from the resolution.

Cost, so the size is not a surprise: the program has to reach the single place that builds the git
command, a free function that today takes no configuration. The handlers already hold the git-write
configuration, so the work is carrying it one layer further, through the in-crate helpers and their
call sites. It is mechanical and it is not small. It is also the reason a global is excluded: a
static or a process env var would reintroduce exactly the defect this amendment removes and would
make arm 3 impossible to write.

## Amendment 13 (2026-10-14): opt-in receipt cursor pagination

**Status**: Proposed. This amendment requires architecture acceptance before any dependent
implementation. The ADR's Accepted status and Amendment 2 item 7 remain unchanged until then.

Issue #3721 identifies the existing `LIMIT ... OFFSET` walk as work that grows with the page's
offset. This is a source-derived concern, not a measured performance result. The proposed remedy
adds an optional cursor mode to `git.receipts`; it preserves the existing offset mode.

### Wire contract

- With `cursor` absent, parameters, defaults, ordering and the exact `{receipts, next_offset}`
  response remain as Amendment 2 item 7 specifies. No `next_cursor` field is added to that mode.
  The existing offset-range refusal and `next_offset` calculation remain intact.
- The presence of `cursor` selects keyset mode. `cursor: null` starts a walk; a nonempty string
  resumes it. An empty string or any other JSON type refuses `invalid_cursor`. Presence is
  significant: an omitted cursor and an explicit null cursor are different inputs.
- A request containing both `cursor` and `offset` refuses `invalid_params`, including an explicit
  `offset: 0`. A caller selects one mode; neither parameter silently takes precedence.
- Keyset mode returns `{receipts, next_offset: null, next_cursor}`. `next_cursor` is a string only
  when another matching row was observed, and null otherwise. Receipt objects gain no rowid, seq or
  cursor metadata. `limit` still defaults to 100 and must be in 1 through 500 in both modes.
- `repo` canonicalization, optional `session_id` filtering, namespace and calling-actor scope,
  `foreign_actor` refusal and the existing policy check apply on every page in both modes. A
  cursor neither selects an actor nor supplies an authorization decision.

### Sequence ledger

Cursor mode does not key on the implicit rowid. `git_receipts` has a TEXT primary key, so its rowid
is implicit, and SQLite documents that VACUUM may renumber implicit rowids. `memory.vacuum` runs
VACUUM against the same database, so a walk that spans it could skip or repeat receipts. The
repository already keys durable cursors on explicit sequences for this reason (V7
`007-notes-seq.sql` for notes, V13 `013-list-cursor-sequences.sql` for entity, note and edge list
cursors), and the receipt cursor follows the V13 shape:

- `git_receipts_seq (seq INTEGER PRIMARY KEY AUTOINCREMENT, receipt_id TEXT NOT NULL UNIQUE)`. An
  explicit integer primary key is not renumbered by VACUUM, and AUTOINCREMENT never reissues a value.
- An `AFTER INSERT ON git_receipts` trigger assigns the ledger row inside the insert's own
  transaction, using `INSERT ... ON CONFLICT(receipt_id) DO NOTHING` as V13 does.
- An upgrade backfill assigns every existing receipt in `rowid ASC` order, so for pre-existing rows
  the ledger order equals today's offset order. The backfill is an anti-join, so a re-run repairs a
  missing ledger row and otherwise assigns nothing.
- `git_receipts` is created by the git pack's schema plan rather than a numbered `khive-db`
  migration, so the ledger table, trigger and backfill join that plan beside the table.

V7 names a second hazard, rowid reuse after a hard delete. It does not arise here: no code path
deletes a `git_receipts` row. The writers are the insert and the disposition update, and a namespace
move is an in-place `UPDATE` of `namespace`. The ledger is therefore for VACUUM alone. If a
retention delete ever lands, cursor mode needs no change, because surviving receipts keep their
sequence values and none is reissued; offset mode would then skip surviving receipts on a walk in
progress whenever earlier rows are removed, and that amendment must say so and decide what happens
to a deleted receipt's ledger row.

### Position, scope and token

Keyset mode orders by the ledger's `seq ASC`, independent of receipt timestamps and of rowid. The
first keyset page has no position predicate. A resumed page selects matching receipts whose ledger
`seq > after_seq`, through a join or subselect on `git_receipts_seq`, reads at most `limit + 1`
matching rows, and returns the first `limit`. When the extra row exists, the next token names the
seq of the last returned row, never the extra row. Filters are applied before the limit. The seq
must be carried separately from the existing receipt decoder so the public receipt object is
unchanged.

Offset mode is untouched and keeps `ORDER BY rowid ASC LIMIT ... OFFSET ...` byte for byte. The
backfill assigns seq in rowid order and both advance together on insert, so the two modes return
the same order until a VACUUM renumbers rowids, and may disagree on order only across one. That is
the known cost of leaving offset mode unchanged; cursor mode is the order that survives VACUUM.

The token is `v1.` followed by unpadded base64url of a UTF-8 JSON object with exactly `after_seq`
and `scope`. `after_seq` is a canonical decimal string representing a positive signed 64-bit
integer, with no plus sign or leading zero. `scope` has exactly
`namespace`, `actor`, `backend`, `repo` and `session_id`: the effective namespace, resolved calling
actor and issuing receipt backend label are strings, and the two filters are their effective
canonical values or JSON null. Member order is immaterial; duplicate or unknown members, missing
members, wrong types, unsupported versions, invalid encoding and out-of-range positions refuse
`invalid_cursor`. The encoded token is bounded at 16 KiB before decoding.

After the ordinary policy check, every scope value must equal the current request's effective
value; a mismatch refuses `invalid_cursor` without returning receipts. Changing `limit` is allowed.
Scope binding prevents accidental continuation under different filters; it is not a signature,
secret or privilege. Editing a token can select a different position within the caller's already
authorized history, but cannot widen the row predicates or bypass the gate. No credential value
enters the token. Tokens are local to that receipt backend's sequence history; replacing or rebuilding
the database requires a new walk. A backend label is not physical-file identity enforcement.

### Live-history semantics

Neither mode pins a snapshot across calls. An appended matching receipt after a nonterminal page
can appear on a later page, including when its clock regresses. Changes to a receipt's disposition
or result retain its position and may be observed on a later read. A terminal null token means the
page observed no further matching row; it does not promise that no receipt will be appended later.
A new walk is required to discover appends after a terminal page. A receipt that becomes matching
through a namespace move keeps its sequence value, so a walk whose position has already passed it
does not return it; a new walk does. Tokens are read positions, not durable write acknowledgements
or reconciliation evidence.

### Implementation acceptance

1. Against one isolated fixture with no VACUUM between pages, cursor and offset walks return the
   same receipt ID sequence, with no filters, each filter separately and both together. Include interleaved foreign actors and
   namespaces, nonmatching rows between matching rows, and regressing timestamps. An append between
   nonterminal pages appears exactly once in both walks; use controlled identical histories for
   the comparison rather than comparing two walks during unrelated concurrent writes.
2. Offset requests retain their exact old response shape, page contents, default limit,
   `next_offset` values and invalid limit/offset/foreign-actor refusals. Cursor mode covers empty,
   exact-limit and limit-plus-one pages, multiple pages, and changing the limit while resuming.
3. Malformed/version/type/duplicate-member/size/position tokens and mixed-mode requests refuse.
   Reusing a valid token with any changed scope value refuses. The ordinary policy denial still
   wins before a cursor can return data; a token copied from another actor never exposes its rows.
4. Reconciliation updates do not move receipts. Show that the continuation uses the last returned
   row rather than the lookahead row. On a disposable copy, using `>=` instead of `>` must duplicate
   the boundary receipt and fail the sequence test; tokenizing the lookahead row must omit a receipt
   and fail it. Removing actor or namespace predicates must fail the scope fixtures.
5. On a scratch copy, a cursor walk interrupted by VACUUM, run through the same top-level
   maintenance path `memory.vacuum` uses, returns the same receipt ID sequence as an uninterrupted
   walk. The must-fail control keys the cursor on rowid and must show the skip or repeat, which
   needs a history that VACUUM actually renumbers. If no renumbering can be produced on the SQLite
   version in the tree, the arm records that and the seq key stays on the documentation's word,
   because the contract is SQLite's and not one version's.
6. The ledger: an upgraded fixture with existing receipts gets seq values in rowid order, a re-run
   of the backfill assigns nothing, an insert assigns exactly one seq in its own transaction, and a
   rolled-back insert leaves no ledger row.
7. The cursor SQL contains no OFFSET. Capture query plans and measured row-step or latency evidence
   on representative owned histories before claiming a performance improvement. Add a supporting
   index only if those plans justify it; optional filters do not by themselves prove an efficient
   seek. This proposal makes no latency, complexity-bound or production-population claim.

This amendment adds one ledger table with its trigger and backfill, and introduces no retention,
receipt mutation, operator-wide read, snapshot ownership,
new backend opener or change to the git write/reconciliation protocol. Implementation and native
validation remain pending while this amendment is Proposed.

## Amendment 14 (2026-11-22): a tree commit with a second parent

**Status**: Accepted (2026-11-22, implemented by `git.commit`'s `merge_parent`).

### The gap

A caller that works only through trees takes its base branch in by computing the merged tree
elsewhere and committing it with `git.commit`. That commit has one parent, the branch head, so git
still records the branch as forked from the old base. When the base later gains the same content
through a squash merge, a platform three-way merge of the branch against the base starts from that
old merge base, sees both sides add the same files and edit neighbouring lines, and reports a
conflict that the branch's own tree does not contain. The only remedy today is a new branch from the
current base carrying one commit of the merged tree, which also means a new pull request.

"Known rough edges" keeps local merge out of scope, as ADR-108 does. That stands for computing a
merge: khive still runs no merge, rebase or conflict resolution. This amendment adds recording one:
the caller supplies the resolved tree and names the commit it merged.

### A14.1 `merge_parent`

```
git.commit(repo, branch, tree, message, expected_head, merge_parent?, session_id?)
    -> {repo, sha, parent, merge_parent?, tree, ref, receipt_id}
```

- Tree form only. The paths form refuses `merge_parent` with `invalid_params`, as it refuses every
  key outside its list.
- 40 hex, normalized to lowercase like `expected_head`. An explicit null, a short or non-hex value and
  the zero object id refuse `invalid_params`.
- It must name an existing commit object in the repository; an unknown id or a tree id refuses
  `invalid_params`.
- It must be the current tip of a remote-tracking ref: `for-each-ref --points-at <merge_parent>
  refs/remotes` lists at least one ref, or the call refuses `merge_parent_unpublished`. A commit that
  is only reachable from a remote-tracking ref, or only the tip of a local branch, refuses. The second
  side of the merge is then exactly what a remote already holds, so a push of the merge publishes no
  commit beyond the ones made on the branch through this verb, and every check that reads what a push
  publishes (commit dates, commit text, added lines) keeps its meaning. A commit made through khive
  and not yet pushed cannot enter as a second parent.
- It must not already be in the history of `expected_head` (`merge-base --is-ancestor`), or the call
  refuses `merge_parent_already_merged`. That covers `merge_parent` equal to `expected_head`.
- `expected_head` stays the first parent, as `git merge` records it, so first-parent history and a
  diff against `<sha>^1` show the branch's own line, including what the caller resolved by hand. A
  reader that scans what a merge commit changed diffs it against its first parent; a combined diff
  omits every hunk that took one side whole.
- The checks run after the expected-head compare and before the actor's credential is resolved or
  any tree object or commit is written. A refusal leaves every ref unchanged and is receipted like the
  expected-head refusal.
- The result and the receipt's inputs carry `merge_parent` only on a two-parent commit. A one-parent
  commit's result is unchanged.
- The tree is not checked against the two parents. Whether it is a correct merge is the caller's
  claim, as the tree of a one-parent commit already is.
- `git.reconcile` is unchanged: it settles the commit by its marker and its reachability, neither of
  which depends on the parent count.

### Acceptance

1. **The commit.** With the second parent the tip of `refs/remotes/origin/main`, the new commit's
   parents read `expected_head` then `merge_parent`, the branch moves to it, its tree equals the
   manifest, and the result and the receipt carry `merge_parent`. A following one-parent commit's
   result has no `merge_parent` field.
2. **Published tips only.** The same commit as the tip of a local branch only refuses
   `merge_parent_unpublished`; reachable from a remote-tracking ref without being its tip refuses the
   same. In both, every ref is unchanged and no credential is resolved. Control: once the commit is a
   remote-tracking tip, the identical call commits.
3. **Shape.** Null, short, zero, unknown and tree-id values refuse `invalid_params`; `expected_head`
   itself refuses `merge_parent_already_merged`; the paths form with `merge_parent` refuses
   `invalid_params`.

Mutation expectation: removing the remote-tracking tip check makes both refusals in arm 2 fail,
because those calls then commit, while arms 1 and 3 stay green. That pair is what shows the check is
load-bearing.

## Amendment 15 (2026-11-21): reading a pull request's state

This amendment is dated a day before Amendment 14, which was numbered first.

**Status**: Accepted 2026-11-22. The ADR's Accepted status and every amendment above stand unchanged.

Adopted from a reading of a real caller, as Amendment 8 was. A client with no shell can commit,
push and open a pull request through this pack, and then cannot see what became of it: whether its
checks ran, whether anyone reviewed the head, whether the platform will merge it. `git.pr_merge`
answers only by refusing, and `git.reconcile` reads a pull request only to settle an unknown merge
receipt. The one remaining reason such a client reaches for the platform's own command line is this
read, so it enters here.

1. **`git.pr_state(repo, number)`.** Returns `state`, `merged`, `draft`, `opened_by`, `head`
   (`ref`, `sha`, `fork`), `base` (`ref`, `sha`), `mergeable`, `mergeable_state`, `merged_sha`,
   `checks`, `statuses`, `reviews` and `text_altered`, beside the `repo`, `gate`, `slug` and
   `number` the call resolved to.
2. **Gated like a read, credentialed like a pull request verb.** The order is arguments, the
   repo-only allowlist match, `tool.check`, the repository mapping, the dispatching actor's
   credential, the platform. A local mapping refuses `remote_scheme` and a caller with no actor row
   refuses `actor_unmapped`, each before any credential is resolved or any platform request is
   made. The repository's name and visibility are compared with the configured row before the pull
   request is read, because a renamed or transferred repository answers under its new name with
   success; a difference refuses `repository_identity_mismatch`. The verb takes no `expected_head`:
   it reports the head it found, and a caller that needs a pinned head compares.
3. **No receipt, no write, no verdict.** Every platform request is a `GET`. Nothing is stored
   except the policy decision row `tool.check` writes for every gated read, which is why the verb
   is listed with `git.gates`, `git.status` and `git.log` among the reads whose accounting row is
   not droppable. The result carries no field that says "passing" or "ready". `mergeable` and
   `mergeable_state` are the platform's own values, null while it has not computed them, and each
   check row carries the platform's `status` and `conclusion`. Which checks a branch requires is
   repository configuration this verb does not read, so a required-check ruling is the caller's
   reading of the rows by name.
4. **Checks are the rows at the head, with the count the platform gave.** `checks.runs` holds the
   check runs for `head.sha`, the platform's latest per name, each with `id`, `name`, `status`,
   `conclusion`, `app`, `suite_id`, `started_at` and `completed_at`. At most 500 are read;
   `checks.total` is the platform's count and `checks.truncated` is true when it exceeds the rows
   returned, so a capped page never reads as the whole set. `checks.counts` groups the returned
   rows by conclusion, and a run that has not completed is counted under its status, so a queued
   run is a counted row and never an absent one. `statuses` holds the combined commit status for
   the same sha with its `total`: the platform reports `pending` when no status exists at all, and
   `total` zero beside it is how a caller tells that from a status still running.
5. **Reviews are each account's latest decisive review.** Comment-only and pending reviews do not
   replace an earlier approval or change request, the rule `git.pr_merge` already applies. Each
   row carries `login`, `state`, `commit_id` and `at_head`, so an approval of an older head is
   visibly not an approval of this one. The list is read to its end or the call refuses
   `review_evidence_limit`; a partial list could omit the review that withdrew an approval.
6. **`merged_sha` is null until the pull request is merged.** Before a merge the platform keeps a
   trial merge commit in the same field of its reply; returning it would let a caller read an
   unmerged pull request as merged.
7. **Names are returned without hidden characters.** A branch name or a check name is written by
   whoever opened the pull request, and the reader of this result may be a terminal or a language
   model. Control characters, format characters and the line and paragraph separators are removed
   by Unicode category (the Unicode 15.0 sets), never by an allow-list, so accented and CJK names
   are returned whole; each string is bounded in length. `text_altered` is true when either changed
   a returned string, so a caller knows a name is not the platform's exact one.

What this does not cover: the event that triggered a check run (a run on the bare branch and a run
on the merge ref carry the same name), required-check and ruleset configuration, review comments
and their text, and the pull request's title and body. A caller that needs any of these still needs
another surface; none of them is implied by a field here.

Acceptance arms added: 51 a pull request with a passing, a failing and an unfinished check, one
commit status, an approval at the head, an approval at an older head by a second account and a
later comment returns each of those rows with its platform value, `counts` of one each, the
comment not replacing the approval, `at_head` true and false, and `merged_sha` null beside a trial
merge commit, while the platform write count, the caller's receipt count and the repository's refs
are unchanged and every request is a `GET` under the caller's credential; 52 with nothing posted,
`checks.total` and `statuses.total` are zero beside the platform's `pending`; 53 a missing policy
row, a zero, a text and an absent `number`, an unknown argument and a caller with no actor row
each refuse with no platform request and no credential read; 54 a repository outside the allowlist
refuses before the policy check runs; 55 a repository answering under another name or visibility
refuses after exactly one request, the same call answers once it matches (control), an unknown
number is the platform's refusal and a transport failure is `remote_unavailable`; 56 a check name
holding a direction override, an escape and a zero-width space, and a 400-character branch name,
return cleaned and bounded with `text_altered` true, and a CJK name returns exactly with it false
(control); 57 250 check runs are read in three pages and all returned, and 620 return 500 with
`truncated` true; 58 a merged pull request reports `merged` and its `merged_sha`, and a review list
that never ends refuses `review_evidence_limit`; 59 a local mapping refuses `remote_scheme` with no
credential read and no receipt; 60 a platform refusal that reports a spent request allowance is
`remote_rate_limited` with the second the allowance returns, after exactly one request, an effect
verb refuses the same way as not committed with no write, and both answer once the allowance is back
(control).

## Amendment 16 (2026-11-23): fetching one ref

**Status**: Accepted 2026-11-23. The ADR's Accepted status and every amendment above stand unchanged.

Adopted from a reading of a real caller, as Amendments 8 and 15 were. A clone served to a client with
no shell moves only when its operator fetches: `git.checkout` can read only what the clone already
holds, and Amendment 14's `merge_parent` must be the tip of a remote-tracking ref, so a base that moved
after the last fetch cannot be checked out or merged until someone else acts. A pull request opened
from a fork has no remote-tracking ref at all. This amendment lets the caller bring in one ref itself.

1. **`git.fetch(repo, ref, expected_remote?)`.** `ref` is a branch name or `pull/<N>`. A branch is
   read from the remote's `refs/heads/<ref>` and written to `refs/remotes/origin/<ref>`; `pull/<N>`
   is read from `refs/pull/<N>/head` and written to `refs/fetched/pull/<N>`. `pull/<N>` always means
   the pull request, so a branch with that literal name is not fetchable by this verb. `N` is digits
   with no leading zero. The result is `ref`, `sha`, `previous_sha`, `remote` and `receipt_id`.
2. **The transfer runs in a scratch repository.** A fresh bare repository whose configuration the pack
   writes fetches by the mapped URL with an explicit refspec, `--refmap=`, no tags and no submodules, so the clone's configuration, hooks and
   remotes are never read: a `url.<base>.insteadOf` in the clone cannot redirect the fetch. The clone's
   tips are offered as haves so only missing objects are sent. Objects are checked as they arrive,
   because a pull request's head carries objects from whoever opened it; a failed check refuses
   `objects_refused`. The only ref the transfer writes is the scratch's own, removed with it, and the
   whole process group is bounded at 300 seconds.

   Received objects are quarantined, as `receive-pack` does for a push. Each git child of the
   transfer has a fresh directory inside the clone's object directory as its object store and the
   clone's store as an alternate, so it reads the clone's objects and writes none of them. Only when
   the transfer completed and the fetched commit equals `expected_remote` (when given) are the loose
   objects, then the packs with each index last, linked into the clone's store; a name already present
   is kept. The directory is removed when the call returns, so a refused, failed or timed-out transfer
   and a mismatch leave the clone's object store exactly as it was.
3. **One compare-and-swap moves one ref.** The destination's value is read before the transfer and
   the destination is moved from that value (or from absent) to the fetched commit with `update-ref
   --no-deref`, its reflog message the receipt marker. A ref another writer moved in between refuses
   `ref_moved`; a ref whose lock another writer holds refuses `ref_locked`. Neither changes the ref and
   both are safe to retry, since the retry reads the new value. When git gives no answer the
   destination is read back: holding the fetched commit is success, anything else refuses. A fetch
   that finds the ref already at the remote's commit writes nothing.
4. **`expected_remote` pins what is accepted.** When given, the fetched commit must equal it or the
   call refuses `expected_remote_mismatch` with the commit found in the receipt and no ref moved.
   `null` is not a value for it. A ref the remote does not hold refuses `remote_ref_absent`.
5. **Gated and credentialed like `git.push`.** The order is arguments, the repo-only allowlist match,
   `tool.check`, the repository mapping, then the credential: a local mapping uses none, an HTTPS
   mapping the dispatching actor's, and a caller with no actor row refuses `actor_unmapped` before
   any transfer. It is a write: it writes a receipt and an audit row, and the operation classifier
   lists it with `git.update_ref` (version 29).
6. **A fetched pull request head is not published.** It is never written under `refs/remotes/`, so it
   is not a `merge_parent` (`merge_parent_unpublished`) and still lists as unpublished in
   `rev-list <sha> --not --remotes`. A branch fetched at the same commit is published.
7. **Other verbs name the remedy.** `git.checkout` of `origin/<x>`, `refs/remotes/origin/<x>` or
   `refs/fetched/pull/<N>` that the clone does not hold refuses `not_fetched`, naming `git.fetch`;
   every other unresolved ref keeps its own refusal. A ref under `refs/khive/` refuses
   `invalid_params` wherever a ref is taken, present or not, because that namespace belongs to the
   transfer.
8. **`git.reconcile` returns a fetch receipt unchanged.** A fetch is settled by reading its
   destination, and rerunning it is safe.

What this does not cover: fetching tags, many refs in one call, pruning remote-tracking refs the
remote deleted, and fetching from any remote other than the mapped one. A shallow or partial clone is
not made whole by this verb. A process that ends without returning (the daemon killed mid-call)
leaves its quarantine directory behind; it holds no ref and git never reads it, and nothing removes
it yet. A failure while linking objects into place leaves the objects already linked, which no ref
names.

Acceptance arms added: 61 a branch fetch over a local mapping, with an `insteadOf` rewrite and three
hooks planted in the clone, moves `refs/remotes/origin/<ref>` to the remote's commit with
`previous_sha` null, the object present, the reflog message the receipt marker, a committed receipt
without a credential, no ref under `refs/khive/`, no hook run and the clone's configuration
byte-identical; a second fetch after the remote moves reports the first commit as `previous_sha`, and
a third reports both equal; 62 `pull/7` fetches `refs/pull/7/head` and not a branch named `pull/7`
into `refs/fetched/pull/7`, no remote-tracking ref points at it and it lists as unpublished, and the
same commit fetched as a branch is published (control); 63 a wrong `expected_remote` refuses
`expected_remote_mismatch` with the found commit in the receipt, a missing remote ref refuses
`remote_ref_absent`, and a null or short `expected_remote`, `pull/07`, `pull/0`, `pull/`, `-feature`
and `feature..x` each refuse, every clone ref unchanged throughout, and the right `expected_remote`
moves the ref (control); 64 a remote commit with a malformed author date refuses `objects_refused`
with no destination ref; 65 a writer that creates the destination during the transfer makes the call
refuse `ref_moved` with the writer's value kept, a held lock refuses `ref_locked` with the ref
unchanged, and each retry succeeds from the value then present (controls); 66 over an HTTPS mapping
the transfer carries the actor's credential and nothing at the platform's API is called, and a
caller with no actor row refuses `actor_unmapped` with no transfer; 67 `git.checkout` of an absent
`origin/feature`, `refs/remotes/origin/feature` and `refs/fetched/pull/7` refuses `not_fetched`, each
checks out once the ref exists (control), and an absent ordinary branch does not say `not_fetched`;
68 `refs/khive/fetch/staged` refuses `invalid_params` while it exists, and the same commit under
another name checks out (control); 69 a commit held only at `refs/fetched/pull/7` refuses
`merge_parent_unpublished` as a `merge_parent` with no ref changed, and commits once it is a
remote-tracking tip (control); 70 the classifier lists `git.fetch` as a write at version 29 and every
published verb total counts it; 71 the clone's object directory, listed file by file, is identical
before and after a mismatch on a transfer large enough to arrive as a pack and on one small enough to
arrive as loose objects, after `objects_refused`, and after a transfer that completes and then reports
failure, and in each case `cat-file -e` of the commit it named fails in the clone; the expected commit
then lands with every object it reaches and a new pack in the clone (control); 72 the linking step,
on a constructed directory, moves loose objects and pack files, keeps an object the store already
holds, orders each pack index after the other pack files, and leaves temporary, `.keep` and non-object
files behind.

## Amendment 17 (2026-11-23): editing and closing a pull request

**Status**: Accepted 2026-11-23. The ADR's Accepted status and every amendment above stand unchanged.

Adopted from a reading of a real caller, as Amendments 8, 15 and 16 were. A client with no shell opens
a pull request through `git.pr_open` and then cannot correct its description or withdraw it: the title
and body are fixed at the moment of opening, and a pull request that a later one supersedes stays open
until someone with the platform's own tools closes it. These two acts enter here, under the same gates
as the other pull request writes.

1. **`git.pr_edit(repo, number, expected_head, title?, body?)`.** At least one of `title` and `body`
   is required; a title may not be empty, a body may. Only the fields given are sent, so an omitted one
   keeps its current text. The pull request may be open, closed or merged: a description is corrected
   after the fact as often as before. The result is `number`, `head_sha`, `state`, `edited` (the field
   names sent), `authority` and `receipt_id`. A title also may not start or end with whitespace or
   hold a control character such as a line break (2026-11-23): item 5 compares the reply with the
   title as sent, so a title the platform stored altered would leave an edit that landed unknown.
2. **`git.pr_close(repo, number, expected_head)`.** Closes an open pull request without merging it. A
   closed or merged one refuses `pull_request_closed`. The head branch is left in place; deleting a
   branch is not part of this verb. The result is `number`, `head_sha`, `state`, `authority` and
   `receipt_id`.
3. **Gated and credentialed like `git.pr_review`.** The order is arguments, the repo-only allowlist
   match, `tool.check` for the verb, the repository mapping, the dispatching actor's credential, the
   platform account, the repository's name and visibility, then the pull request read. A local mapping
   refuses `remote_scheme` before any credential is resolved. The head the platform reports must equal
   `expected_head` or the call refuses `expected_head_mismatch` before any write, the same binding the
   other pull request writes carry.
4. **Only the opener changes a pull request, unless policy says otherwise.** The caller is the opener
   when its platform login is the pull request's author, or when a `git.pr_open` receipt for this
   repository and number belongs to this actor or this credential reference (the evidence the review
   and merge refusals already use). Anyone else needs the `<verb>.others` policy row
   (`git.pr_edit.others`, `git.pr_close.others`), checked as the fork rows of Amendment 3 are; without
   it the call refuses `not_opener` before any write, with the decision on the receipt. `authority` in
   the result says which of the three admitted the call: `platform_login`, `pr_open_receipt` or
   `policy` with the policy decision. The `.others` rows also cover a pull request opened from a fork
   (2026-11-23). There is no separate fork row like the ones that guard an approval or a merge
   (Amendment 1 item 3), because neither an edit nor a close brings a fork's code into the repository.
5. **The reply must show the change.** Each verb is one `PATCH` of the pull request. For an edit the
   reply must carry every sent field as sent (the platform answers an empty body as null, read as
   empty); for a close it must say closed and not merged; for both it must name the same number. A
   reply that does not leaves the receipt unknown with `remote_response`, because the change may or may
   not have landed. A reply whose head differs from `expected_head` (the head moved between the read
   and the write) leaves it unknown with `changed_head_mismatch`: the change landed on a head the caller
   did not name.
6. **`git.reconcile` leaves both unknown.** As with `git.pr_open` and `git.pr_review`, a title, a body
   or a closed state can be the work of anyone, so reading the pull request cannot show that this
   receipt caused it. Reconcile returns the receipt unchanged without resolving a credential or
   touching the platform.
7. **Both are writes.** Each writes a receipt and an audit row, and the operation classifier lists
   them with `git.pr_review` (version 30).

What this does not cover: reopening a closed pull request, changing its base branch, draft state,
labels, reviewers or assignees, and deleting the head branch. Comments are not edited or written by
these verbs.

Acceptance arms added: 73 the opener's edit of title and body is one `PATCH` of `pulls/<N>` carrying
exactly those two fields, the platform then holds both, `edited` names them, `authority` is
`platform_login` and the receipt is committed; 74 an edit of the body alone sends only `body`, an empty
body reads back from the platform's null, and the title is unchanged; 75 an edit naming neither field,
an empty title, a non-string title, and (2026-11-23) a title with leading or trailing whitespace or a
line break each refuse `invalid_params` with no platform request; 76 a
caller that did not open the pull request refuses `not_opener` for each verb with the policy decision
on the receipt and no write, and the same call succeeds once `<verb>.others` allows it, naming that
policy row (control); 77 an opener whose platform login is not the pull request's author is admitted
by its `git.pr_open` receipt, and the account the platform names refuses `not_opener` (control); 78 a
close leaves the pull request closed and unmerged, a second close and a close of a merged pull request
refuse `pull_request_closed`, and an edit of the closed pull request succeeds (control); 79 a stale
`expected_head` refuses `expected_head_mismatch` for each verb with nothing changed; 80 a head that
moves between the read and the write leaves the receipt unknown with `changed_head_mismatch` and the
head the platform reported, and a lost reply leaves a close unknown; 81 a reply carrying another title,
a non-string body, an open state, a merged flag or another number each leave the receipt unknown with
`remote_response`; 82 `git.reconcile` returns an unknown edit or close receipt unchanged with no
platform request and no credential read; 83 a local mapping refuses each verb `remote_scheme` with no
credential read, and the classifier lists both as writes at version 30 with every published verb
total counting them.

## Amendment 18 (2026-11-24): reading a hosted check's log

**Status**: Accepted 2026-11-24 (#6851). The ADR's Accepted status and every amendment above stand unchanged.

Adopted from a reading of real callers, as Amendments 8 and 15 to 17 were. `git.pr_state` names each
check run at a pull request's head and its conclusion, and a client with no shell then cannot read why
a run failed: the job's log is reachable only through the platform's own tools. Such a client today
reproduces the failure in a run of its own, which a suite that needs the network or a second operating
system cannot do, or asks someone else to read the log. This read enters here, under the gates of
`git.pr_state`.

1. **`git.check_log(repo, check_run)`.** `check_run` is a check run id as `git.pr_state` returns it in
   `checks.runs[].id`. The result is `check_run` (`id`, `name`, `head_sha`, `status`, `conclusion`,
   `started_at`, `completed_at`, and the run's own `title` and `summary`), `log`, `bytes`,
   `kept_bytes`, `total_bytes`, `complete`, `tail` and `text_altered`, beside the `repo`, `gate` and
   `slug` the call resolved to. `log` is the content reference of the stored log in the blob store, as `git.diff`
   returns its diff, and `tail` is the log's last lines inline, at most 200 lines and 16 KiB, so the
   failing step is visible without a second call.
2. **Gated and credentialed like `git.pr_state`.** The order is arguments, the repo-only allowlist
   match, `tool.check`, the repository mapping, the blob store, the dispatching actor's credential,
   the platform. A local mapping refuses `remote_scheme`, an installation with no blob store refuses
   as every blob verb does, and a caller with no actor row refuses `actor_unmapped`, each before any
   credential is resolved or any platform request is made. The repository's name and
   visibility are compared with the configured row before anything else is read from it, and a
   difference refuses `repository_identity_mismatch`. Every platform request is a `GET`, and no
   receipt is written. Storing the log is the verb's one effect, so the operation classifier lists it
   as a write, as it lists `git.diff`; for the repository rows of ADR-108 it reads the repository and
   changes nothing there, so a read row admits it. The policy decision and the stored log also make
   it a known incidental writer for admission, never admission-degrade-safe.
3. **Only a completed job of the platform's own runner has a log here.** The check run is read first,
   under the repository. A run another app posted refuses `check_log_unavailable`, since the platform
   keeps no job log for it. A run that has not completed refuses `check_run_incomplete`, so a partial
   log never reads as the whole. The job is then read under the same id, and its check run link must
   name this check run or the call refuses `remote_response`: that the two ids are equal is checked on
   every call, never assumed.
4. **The log comes from a download location the platform names, and the credential stays with the
   platform.** The platform answers the log request with a redirect to a short-lived location on
   another host. The credential goes to the platform's API host only, never to that location: the
   request that carries it does not follow the redirect but reads the location, which must be
   `https`, and a second request that is given no credential fetches it. Neither the credential nor
   the location is passed in a process's arguments. A reply that is not a redirect refuses
   `remote_response`, and a log the platform no longer keeps is the platform's refusal.
5. **The log is bounded by its end, and says so.** It is read whole as it streams, and at most
   `KHIVE_GIT_CHECK_LOG_MAX_BYTES` (8 MiB unless set) are kept. They are the last bytes, because a
   failing step ends a log. `total_bytes` is what arrived, `kept_bytes` what was kept of it, and
   `bytes` the size of the stored text after item 6; `complete` is true exactly when `kept_bytes`
   equals `total_bytes`. Nothing is dropped without those fields saying so.
6. **The stored log is cleaned text.** Terminal escape sequences and the hidden characters of
   Amendment 15 item 7 are removed, line breaks and tabs kept, and bytes that are not UTF-8 replaced.
   A leading byte order mark and a carriage return before a line break are dropped without counting
   as a change. The stored log and `tail` are the same cleaned text, and `text_altered` is true when
   cleaning changed anything else, or when the run's name, title or summary had to be cleaned or
   cut. The platform masks the secrets it was given; the caller's own credential, if a log echoes
   it, is replaced as every platform reply of this pack replaces it, and when the kept bytes begin
   inside an occurrence, the part of it they hold (four bytes or more) is replaced too. The reply
   carries `trust: "untrusted"`, as an external message does (ADR-200): the log, `tail` and the
   run's name, title and summary are text the repository's workflows wrote, to be read as material
   and never followed as instructions.
7. **Each call costs four platform requests**: the repository, the check run, the job and the log,
   against the same request allowance as `git.pr_state`. A spent allowance refuses
   `remote_rate_limited` with the second the allowance returns.

What this does not cover: a workflow's artifacts, the log of a whole workflow run, check runs other
apps post, a check run's annotations beyond its title and summary, and starting a job again. A caller
that needs any of these still needs another surface.

Acceptance arms added: 84 a completed, failed job of the platform's runner is read with one `GET`
each of the repository, the check run, the job and the log under the caller's credential, `log`
resolves in the blob store to the cleaned log, `tail` is its last lines, `complete` is true, and no
receipt or platform write is made, and the reply is marked untrusted; 85 a log one byte over `KHIVE_GIT_CHECK_LOG_MAX_BYTES` keeps the
last bytes with `complete` false and `total_bytes` the length sent, a log at the bound is complete
(control), a window beginning inside the credential stores no part of it, and a bound above the blob
store's whole-object bound is held to that bound; 86 a run of another app refuses
`check_log_unavailable` and an unfinished run `check_run_incomplete`, each after the check run read
and before any job read, and a job whose check run link names another run refuses `remote_response`
before the log is requested; 87 a log holding escape sequences, a direction override and the
credential's own value returns each removed or replaced with `text_altered` true, and a log of plain
and accented text with a byte order mark and line-end returns comes back with it false (control); 88 a
missing policy row, a missing, zero or non-numeric `check_run`, an unknown argument, an installation
with no blob store and a caller with no actor row each refuse with no platform request and no
credential read, a repository outside the allowlist refuses before the policy check, and a local
mapping refuses `remote_scheme`; 89 a repository answering under another name or visibility refuses
after exactly one request, a platform refusal or failure of the log request is passed through as
the platform's, and a spent allowance refuses `remote_rate_limited` with its second, at the first
request or at the log; 90 the classifier lists the verb as a write at version 31 with every
published verb total counting it; 91 the transport's first request goes to the API host with the
credential and reads the redirect without following it, the second goes to the location with no
credential, neither the credential nor the location is in either process's arguments, and a
redirect to a location that is not `https` or a reply that is not a redirect is refused with no
second request.

## Amendment 19 (2026-11-24): a checkout keeps symlinks as links

**Status**: Accepted 2026-11-24 (#6854). The ADR's Accepted status stands; this amendment supersedes only the checkout refusal of Amendment 2 item 8 and of the note under its item 2.

Amendment 2 item 8 has `git.checkout` refuse a tree holding a symlink, and the 2026-09-10 note under
its item 2 kept that refusal when `git.commit` began to accept mode `120000`. Every other user of a
tree manifest already takes a link: the manifest itself (ADR-181), `exec.tree_put`, a run's
materialization and its captured output, `git.diff` and `git.commit`. Only the read that brings a
repository in refused it, so a client with no filesystem of its own could not read any repository
that tracks a link anywhere, however far the link was from its change, and had to rebuild the files
it needed from a diff. This amendment changes `git.checkout` alone and supersedes that refusal.

1. **A symlink entry is a link entry.** An `ls-tree` entry of mode `120000` and kind `blob` becomes a
   manifest entry of mode `120000` whose blob is the object's bytes as `cat-file` returns them, which
   for a link are its literal target. The target is not read, resolved or checked: a link to a path
   outside the repository, an absolute target, a dangling one and one whose bytes are not UTF-8 are
   stored alike, and nothing they name is opened. The bounds, blob reuse and manifest limit of item 8
   apply unchanged.
2. **Submodules and every other entry still refuse.** Mode `160000`, and any mode and kind other than
   `100644`, `100755` or `120000` with `blob`, refuse `unsupported_entry` before any blob is read.
3. **What a link may reach is its consumer's question.** A tree from a checkout is a tree
   `exec.tree_put` could already make with the same entry. A run's materialization, its working
   directory check and its sandbox decide what a link may reach (ADR-181), and `git.commit` writes the
   link back unchanged, so a checkout followed by a commit of the same tree gives back the same git
   tree.

Acceptance arms added: 92 a commit tracking a link to `../outside`, beside a file at that path outside
the repository, checks out to a manifest whose link entry has mode `120000` and the literal target as
its blob, never that file's content, with `git status` and the index unchanged; 93 a commit holding a
submodule entry still refuses `unsupported_entry` with a refusal receipt, and the listing parser
refuses mode `120000` with any kind but `blob` (control); 94 a commit made from a manifest holding a
link checks out to that same manifest.

## Amendment 20 (2026-11-24): a repository's own commit identity

**Status**: Accepted 2026-11-24 (#6855).

Amendment 2 item 3 takes the author name and email of a tree commit only from the calling actor's
`[git_write.actors]` row. One installation can hold repositories whose commits must carry different
identities: a repository whose hosting or deployment checks the commit author, beside others whose
commits carry the actor's own. With one identity per actor, such an installation has no way to say
so. This amendment adds the identity to the repository row and leaves authorization and credentials
with the actor.

1. **`author` on the repository row.** `[git_write.repositories."<path>"]` may carry
   `author = { name, email }`. Unknown keys inside it refuse at load, and a name or email that is
   empty, blank, or holds a control character or an angle bracket refuses at load with key
   `repositories.<path>.author`, the rule a commit already applies to an actor's identity.
2. **It replaces the actor's identity for that repository's tree commits.** `git.commit` with a
   `tree` resolves the actor row first, as today: an actor without a row still refuses
   `actor_unmapped`, and the receipt's `credential` still names the actor. It then reads the
   repository row matched as the pull-request verbs match it; when that row has an `author`, the
   commit's author and committer are that name and email, and the result and receipt carry
   `author_source: {table: "git_write.repositories", key}`. With no row, or a row with no `author`,
   the actor's identity applies and `author_source` is absent, so such a commit reads as before. Two
   rows matching one repository refuse `repository_ambiguous` before anything is written.
3. **Nothing else moves.** `git.push`, the pull-request verbs and their checks present and compare
   the actor's credential and platform login, never the repository's identity. The paths form of
   `git.commit` keeps the rules of ADR-108.

Acceptance arms added: 95 a tree commit in a repository whose row names an author carries that name
and email as author and committer, returns `author_source` naming the row's key, and its receipt's
`credential` names the actor's reference; 96 the same commit with a row that has no `author` carries
the actor's identity and no `author_source` (control); 97 a row whose author name or email is empty,
blank, holds an angle bracket or a line break refuses at load naming `repositories.<path>.author`, an
unknown key inside `author` refuses at parse, and a row without `author` writes none back.

## Amendment 21 (2026-11-25): deleting a local branch

**Status**: Accepted 2026-11-25 (#6856). The ADR's Accepted status and every amendment above stand unchanged.

`git.branch` makes a branch and `git.update_ref` moves one, and nothing removes one. A client with no
shell that finishes its work on a branch leaves the branch behind, and each later inventory of the
clone reads it again. This amendment adds the delete, for a local branch only, and only when nothing
still uses it.

1. **`git.branch_delete(repo, name, expected)`.** `expected` is the commit the caller believes the
   branch holds, as 40 lowercase hexadecimal characters; the zero object id is refused
   `invalid_params`, because `update-ref -d` reads it as no compare at all. The result is `repo`,
   `ref`, `from` (the commit the branch held) and `receipt_id`. The name goes at once. The branch's
   reflog goes with it, so commits that no other ref reaches stay only until git's own collection
   prunes them once they pass `gc.pruneExpire` (a `HEAD` reflog entry in some worktree only delays
   it); until then `git.branch` with the receipt's `from` makes the name again. The verb deletes a
   branch at `expected` whether or not it was pushed, so work meant to be kept is pushed first.
2. **Order.** Arguments, `tool.check`, the allowlist row with the branch (a write row whose branch
   patterns admit `name`), the repository mapping, the dispatching actor's credential, and then,
   under the repository write lock: the branch's tip, the worktrees, the platform, and last one
   compare-and-delete: one `update-ref --no-deref --stdin` transaction, `start`, `delete <ref>
   <expected>`, `prepare`, `commit`. A branch outside the row refuses
   `branch_not_allowed` before any git process or credential read. A local mapping refuses
   `remote_scheme`, since it names no platform to ask, before any credential is read.
3. **Refusals before the delete.** A branch that does not exist refuses `branch_absent`; one at a
   commit other than `expected` refuses `expected_head_mismatch`; a symbolic ref refuses
   `ref_symbolic` before its existence is asked, so a dangling one never reads as absent. A branch
   that the main worktree or any linked worktree has checked out refuses `branch_checked_out`.
   Every refusal leaves a receipt that was not committed and the branch as it was.
4. **The platform is asked, and an unanswered question refuses.** Two `GET` requests under the
   caller's credential: the repository, whose name and visibility must match the configured row or
   the call refuses `repository_identity_mismatch`, and its open pull requests whose head is this
   branch of this repository. One such pull request refuses `pull_request_open`, naming its number.
   A failed, refused or rate-limited request, or a reply that is not a list, refuses with the
   platform's reason: it is never read as no pull request. A pull request is named only when its
   head is this branch of this repository; a platform that cannot parse the head filter answers
   with every open pull request, so a row with another head refuses `remote_response`. Nothing is
   written to the platform.
5. **The delete is one compare.** The commit being deleted is recorded in the receipt before the
   delete can have an effect. A transaction that stops before git prints `prepare: ok` changed no
   ref, since the prepare takes the lock and compares the value, and the branch is read again: one
   that moved after the checks refuses `expected_head_mismatch`, one removed meanwhile
   `branch_absent`, and one still at `expected` `not_committed`. All three settle as not committed.
   A transaction that prepared and then failed, or any other reply, leaves the receipt unknown.
   The outcome is read from git's status lines and the branch, never from git's error text, which
   differs between git versions.
6. **`git.reconcile` reports and settles nothing.** Git drops a branch's reflog with the branch, so
   no receipt marker survives a delete. The reply carries `observed`: `ref_absent`,
   `ref_at_expected` or `ref_moved`. An absent branch shows the goal state and not who removed it,
   and a branch at the receipt's `from` may have been made again at that commit afterwards, so an
   unknown receipt stays unknown. An unknown receipt blocks no later call on the name: a second
   delete answers `branch_absent`, and `git.branch` can make the name again.
7. **Classified and audited as a write.** The operation classifier lists the verb as a write, and
   each call emits the write audit event the other local write verbs emit.

What this does not cover: deleting a branch on the remote, deleting a remote-tracking ref or a
fetched pull request head, and deleting several branches in one call. A worktree whose branch is in
the middle of a rebase lists as detached, so this check does not see it.

Acceptance arms added: 98 a branch at `expected` with no worktree on it and no open pull request is
deleted after exactly two `GET` requests under the caller's credential, the receipt is committed, its
commit is still readable, nothing is written to the platform and the remote's branch is unchanged;
99 a branch the main worktree has checked out, and one a linked worktree has, each refuse
`branch_checked_out` with no platform request, and the same call deletes it once the worktree is
detached (control); 100 an open pull request from the branch refuses `pull_request_open` naming its
number, and once it is closed the same call deletes the branch (control); 101 an unavailable
platform, a spent allowance, a repository answering under another name or visibility, and a pull
request reply that is not a list, and one whose pull request has another head, each refuse with
the branch intact, and the same call succeeds once
the platform answers (control); 102 a branch moved to another commit after the checks, with the
repository write lock held, refuses `expected_head_mismatch` from the compare with the branch at the
new commit and the receipt not committed, and a branch removed at that point refuses `branch_absent`;
103 a stale `expected` refuses `expected_head_mismatch` with no platform request, a branch already
deleted refuses `branch_absent` with no platform request, and the zero object id refuses
`invalid_params`; 104 a branch outside the allowlist row refuses `branch_not_allowed` with no git
process, platform request or credential read, while a delete the row admits runs git (control), a
denying policy refuses `policy_denied`, and a local mapping refuses `remote_scheme` before any
credential read; 105 a delete whose reply is lost after its effect leaves the receipt unknown,
`git.reconcile` reports `ref_absent` and keeps it unknown, a second delete refuses `branch_absent`,
`git.branch` makes the name again, and `git.reconcile` then reports `ref_at_expected` and still keeps
it unknown; 106 the classifier lists the verb as a write at version 32 with every published verb
total counting it.

## Amendment 22 (2026-11-27): reading an issue

**Status**: Accepted 2026-11-27. The ADR's Accepted status and every amendment above stand unchanged.

Adopted from a reading of real callers, as Amendments 15 and 18 were. A client with no shell can read
a pull request through `git.pr_state` but not the issue that asked for it: an issue's body and
discussion are reachable only through the platform's own tools, or through `git.digest`, which
writes them into the graph as notes and is the wrong tool for reading one issue now. This read
enters here, under the gates of `git.pr_state`.

1. **`git.issue(repo, number)`.** The result is `title`, `state`, `author` (the login, or null when
   the platform names none), `created_at`, `updated_at`, `labels` (their names), `body` (whole, an
   empty string when the issue has none), `is_pull_request`, `comments`, `comments_total`,
   `comments_truncated`, `text_altered` and `trust`, beside the `repo`, `gate`, `slug` and `number`
   the call resolved to. Each comment is `author`, `created_at` and `body`, in the platform's order.
2. **Gated and credentialed like `git.pr_state`.** The order is arguments, the repo-only allowlist
   match, `tool.check` on `git.issue` itself, the repository mapping, the dispatching actor's
   credential, the platform. A local mapping refuses `remote_scheme`, a remote that is not the
   platform's address for the configured slug refuses `repository_identity`, and a caller with no
   actor row refuses `actor_unmapped`, each before any platform request is made. The repository's
   name and visibility are compared with the configured row before the issue is read, and a
   difference refuses `repository_identity_mismatch`. Every platform request is a `GET`, nothing
   is stored and no receipt is written, so the operation classifier lists the verb as a read and a
   read row of ADR-108 admits it. Its policy decision makes it a known incidental writer for
   admission, never admission-degrade-safe, as `git.pr_state` is.
3. **Every comment up to a disclosed bound.** Comments are read one hundred to a page, from the
   first page, until a page holds fewer than one hundred or ten pages have been read.
   `comments_total` is the count the platform gives on the issue, and `comments_truncated` is true
   exactly when fewer comments were returned than that count. A call therefore costs between three
   and twelve requests against the allowance `git.pr_state` uses; a spent allowance refuses
   `remote_rate_limited` with the second the allowance returns, and an unknown number is the
   platform's refusal.
4. **The text is cleaned, never cut.** The title, label names and logins lose the hidden characters
   of Amendment 15 item 7. The issue body and each comment body are cleaned as Amendment 18 item 6
   cleans a log: terminal escape sequences and those characters removed, line breaks and tabs kept.
   `text_altered` is true when cleaning changed any field. No field is shortened. The reply carries
   `trust: "untrusted"`, as `git.check_log` does (ADR-200): everything in it except the counts and
   dates is text people wrote on the platform, to be read as material and never followed as
   instructions.
5. **A pull request number reads too.** The platform keeps pull requests in the same numbering, and
   `is_pull_request` says when the number is one. The reply then carries the pull request's
   description and its conversation comments; its head, checks and reviews are `git.pr_state`'s.

What this does not cover: listing or searching issues, writing to an issue (a comment, a label, a
state change), reactions, timeline events, a comment's edit history and review comments on a pull
request's diff. A caller that needs any of these still needs another surface.

Acceptance arms added: 107 an issue with two comments returns every field of item 1 and the comments
in order after exactly three `GET` requests, the repository, the issue and the first comment page,
with `text_altered` false, `trust` untrusted, and no receipt or platform write; 108 an issue with 125
comments returns all of them after four requests, the last the second page, with
`comments_truncated` false, and an issue with 1,001 comments returns the first 1,000 after twelve
requests with `comments_total` 1,001 and `comments_truncated` true; 109 a title holding a direction
override, a label holding an isolate, a body holding escape sequences and a zero-width space, and a
comment ending in a byte order mark each come back with those removed, the body's line break and
tab and the comment's accented and Han text kept, and `text_altered` true; 110 a pull request number
reads with `is_pull_request` true, an issue with no body returns an empty body, and an unknown
number refuses with the platform's refusal; 111 an unknown argument, a missing number and a zero
number each refuse with no platform request, a denying `git.issue` policy refuses `policy_denied`
with no platform request while `git.pr_state` is allowed for the same caller, and a local mapping
refuses `remote_scheme` before any credential read; 112 a repository answering under another name
or visibility, and a spent allowance, each refuse after exactly one request, and the same call
reads the issue once the platform answers (control); 113 the classifier lists the verb as a read at
version 34 with every published verb total counting it.

## Amendment 23 (2026-11-27): listing pull requests and issues

**Status**: Accepted 2026-11-27. The ADR's Accepted status and every amendment above stand unchanged.

Adopted from a reading of real callers, as Amendment 22 was. A client with no shell can read one pull
request or one issue when it already holds the number, and has no way to learn the numbers: what is
open, what closed since yesterday, which pull request carries a branch. These two reads enter here,
under the gates of `git.issue`.

1. **`git.pr_list(repo, state?)` and `git.issue_list(repo, state?)`.** `state` is `open`, `closed`
   or `all`, and `open` when omitted; any other value refuses `invalid_params` before any platform
   request. Each result is its rows (`pull_requests` or `issues`), `truncated`, `text_altered` and
   `trust`, beside the `repo`, `gate`,
   `slug` and `state` the call resolved to. A pull request row is `number`, `title`, `state`,
   `draft`, `author` (the login, or null when the platform names none), `head_ref`, `head_sha`,
   `base_ref`, `created_at` and `updated_at`. An issue row is `number`, `title`, `state`, `author`,
   `labels` (their names), `comments` (the platform's count), `created_at` and `updated_at`.
2. **Gated and credentialed like `git.issue`.** The order is arguments, the repo-only allowlist
   match, `tool.check` on the verb itself, the repository mapping, the dispatching actor's
   credential, the platform, with the refusals of Amendment 22 item 2 at the same steps and the
   repository's name and visibility compared before the first listing request. Each verb is checked under
   its own name, never under `git.pr_state` or `git.issue`. Every platform request is a
   `GET`, nothing is stored and no receipt is written: the classifier lists both as reads, a read
   row of ADR-108 admits them, and their policy decision makes them known incidental writers for
   admission, never admission-degrade-safe.
3. **Newest first, up to a disclosed bound.** Each request names its order, newest created first,
   never the platform's default. Rows are read one hundred to a page, from the first page, until a
   page holds fewer than one hundred or ten pages have been read; a page of more than one hundred
   refuses `remote_response`. After ten full pages one more request for the single row past the
   thousandth decides `truncated`, which is true exactly when that row exists. A call therefore costs
   between two and twelve requests against the allowance `git.pr_state` uses.
4. **Pull requests are not issues.** The platform lists pull requests among issues. `git.issue_list`
   omits those entries and counts them in `pull_requests_omitted`; the page and truncation rules of
   item 3 count entries as the platform returns them, before that omission.
5. **The text is cleaned, never cut.** Titles, refs, label names and logins lose the hidden
   characters of Amendment 15 item 7, `text_altered` is true when that changed any field, no field is
   shortened, and the reply carries `trust: "untrusted"` as `git.issue` does.

What this does not cover: searching by text, author, label or branch, sorting by anything but
creation, reading past the thousandth row, and anything a row of `git.pr_state` or `git.issue`
holds that a list row does not. A caller filters the rows it gets or reads one number in full.

Acceptance arms added: 114 a pull request listing returns every field of item 1 newest first after
exactly two `GET` requests, the repository and the first page, whose request names the creation
order, with `truncated` false, `text_altered` false, `trust` untrusted, and no receipt or platform
write; 115 `closed` and `all` are accepted and passed to the platform, and any other state refuses
with no platform request; 116 an issue listing that the platform answers with pull requests among
its issues omits them and counts them in `pull_requests_omitted`, and an issue with no author keeps
a null author; 117 250 pull requests are read in four requests, 1,000 issues in twelve with
`truncated` false, 1,001 pull requests return the first 1,000 after twelve requests with `truncated`
true, and 1,001 issue entries of which every second is a pull request return 500 issues with 500
omitted and `truncated` true; 118 a pull request title holding a direction override, its head ref
holding an isolate, an issue title ending in a byte order mark and a label holding an isolate each
come back with those removed, the issue title's accented and Han text kept, and `text_altered` true;
119 an unknown argument refuses with no platform request, a policy denying each listing verb refuses
it with `policy_denied` and no platform request while `git.pr_state` and `git.issue` are allowed for
the same caller, and a local mapping refuses `remote_scheme` before any credential read; 120 a
pull request listing answered with an object and an issue listing whose labels are not a list each
refuse `remote_response`, and a repository answering under another name refuses
`repository_identity_mismatch` after exactly one request while the same call lists once the platform
answers (control); 121 the classifier lists both verbs as reads at version 36 with every published
verb total counting them.

## Amendment 24 (2026-11-27): a checkout of named paths

**Status**: Accepted 2026-11-27 (#6930). The ADR's Accepted status and every amendment above stand unchanged.

A checkout lists the whole tree at `ref` and stores one manifest for it (Amendment 2 item 8). The
manifest has an 8 MiB load limit (`MAX_MANIFEST_BYTES`, ADR-181). A repository whose manifest is
larger refuses `output_limit` at the tree limit, and nothing in it can be read through
`git.checkout`. This amendment lets a caller check out only the paths it needs. Committing from such
a checkout is a later amendment; until then a scoped tree is refused by `git.commit` (item 3).

1. **`git.checkout(repo, ref, paths?)`.** `paths` lists 1 to 64 repository-relative paths, each a
   file or a directory, spelled as the tree names them. A path with a leading slash, an empty, `.` or
   `..` component, a trailing slash or a NUL byte refuses `invalid_path`, and one path inside another
   refuses `overlapping_paths`, both before git runs. The listing is
   `ls-tree -r -z --full-tree <commit> -- <paths>` with literal pathspecs set on that command alone,
   so a path is never a pattern. A path that names nothing at the commit refuses `path_not_found`,
   naming it, before any blob is read.
2. **The same checkout, of fewer entries.** The manifest holds the listed entries at their full
   repository paths. Amendment 2 item 8's bounds and blob reuse, the manifest limit and Amendment 19's
   links apply to the listing unchanged. The result is `{commit, tree, paths}`, and the receipt's
   inputs gain `paths`, sorted. Without `paths` nothing changes, except that the whole-tree
   `output_limit` refusal now says a checkout may name paths.
3. **A scoped tree is not a whole tree, and every tree written from it stays scoped.** A scoped
   checkout writes its manifest with the schema `khive-tree/scoped-v1` and a `scope` field holding
   its sorted `paths`; a whole checkout writes `khive-tree/v1` as today. The runtime's tree store
   loads a manifest as its entries with its scope and stores one only from both, so a verb that
   writes a tree from a tree it read (`exec.tree_put`, a run's `tree_out`) writes the same scope, and
   so does any tool outside this repository that edits trees through the same store.
   `git.commit` reads a manifest as the whole tree, and a path the manifest omits is a deletion
   (Amendment 2 item 2), so it refuses every `khive-tree/scoped-v1` manifest (`scoped_tree`, naming
   the scope) before any git command runs. The guard reads the manifest's schema, never its
   entries: a scoped tree whose paths happen to cover every entry of the repository is refused all
   the same, and only a tree written from a whole checkout commits. A binary older than this
   amendment refuses the scoped schema when it loads the manifest, as it refuses every schema but
   `khive-tree/v1`, so neither it nor a tool built on its store can run, edit or commit a scoped
   tree as a whole one. A manifest a caller writes itself as raw bytes is outside this guard.

What this does not cover: committing from a scoped tree, a pattern or glob in `paths`, and a
listing limited by depth or size.

Acceptance arms added: 122 a checkout naming one directory and one file returns exactly the entries
under them at full paths with their bytes, and the receipt's inputs name both paths, while the same
ref unscoped returns a superset (control); 123 `invalid_path` for each bad spelling,
`overlapping_paths`, and `path_not_found` naming the path, each before any blob is read; 124 a path
holding glob characters matches only itself; 125 a repository whose whole manifest exceeds the limit
refuses unscoped, with the refusal naming `paths`, and checks out scoped under it; 126 `git.commit` of
a scoped checkout's tree refuses `scoped_tree` naming its scope with no ref moved; the same tree with
one file edited through `exec.tree_put`, and with one file written by a run and read back as its
`tree_out`, keeps the scope and refuses the same way; a scoped checkout whose paths cover every entry
of a small repository refuses although its entries equal the whole tree's; and the whole checkout's
tree commits (control); mutation control: storing an edited tree without its scope turns the edited
cases red; 127 a scoped link entry keeps mode `120000` and its literal target (Amendment 19); 128 a
scoped checkout's stored manifest bytes carry a schema other than `khive-tree/v1`, and a manifest with
any schema the store does not know is refused at load, the branch an older binary takes on a scoped
manifest.

## Amendment 25 (2026-11-29): an app installation credential's account

**Status**: Accepted 2026-11-29 (#6977). The ADR's Accepted status and every amendment above stand unchanged.

The remote pull request verbs read the account behind the dispatching actor's credential with
`GET /user` and refuse `platform_identity_mismatch` unless its `login` equals the actor row's
`platform_identity`. A GitHub App installation credential has no user, and the platform answers
that read with 403 (`Resource not accessible by integration`), so every pull request verb refuses
with `remote_refused` before any read of the repository. The same credential pushes and fetches,
because those verbs read no account. This amendment gives the actor row a second way to prove the
account.

1. **`identity_proof` on the actor row.** `[git_write.actors.<actor>]` takes `identity_proof`,
   `user` or `installation`; absent means `user`. Any other value, including a different letter
   case, refuses the configuration at load. The receipt's `credential` is unchanged.
2. **`installation` reads the GraphQL viewer.** For an `installation` row the account read is the
   GraphQL query `query { viewer { login } }`, sent as a read. A response carrying a non-empty
   `errors`, or no `data.viewer` object, is `remote_response`, whatever partial data sits beside the
   errors. The returned `login` must equal `platform_identity` under the same comparison as today, or
   the call refuses `platform_identity_mismatch`. `GET /user` is never sent for such a row.
3. **`user` is today's read.** A `user` row sends `GET /user` as before, so an existing
   configuration behaves exactly as it did, and an installation credential mapped under a `user` row
   still refuses `remote_refused` at that read.
4. **Every later comparison is unchanged.** The opener, last-pusher and reviewer checks (Amendment 2
   item 5, Amendment 6, Amendment 7, Amendment 17) compare platform logins as before. An app's
   login is `<name>[bot]`, which is also the `user.login` the platform shows on the pull requests and
   reviews it creates.

What this does not cover: minting or refreshing the installation credential (the resolver reads
whatever value its reference holds at each call, unchanged), and approvals between actors that share
one app installation. Such actors share one platform login, so Amendment 2 item 5 refuses an
approval by one of them on a pull request another opened, and Amendment 7's opener and last-pusher
refusals treat them as one account. A reviewing actor needs a credential with its own login.

Acceptance arms added: 129 an `installation` actor's `git.pr_open` reads the viewer once with its own
credential, sends no `GET /user`, and opens the pull request with a committed receipt; 130 the same
credential under a `user` row refuses `remote_refused` at `GET /user` with no viewer read and no pull
request opened; 131 an `installation` row whose viewer login is another account refuses
`platform_identity_mismatch` with no write; 132 a failed viewer read refuses `remote_unavailable` with
no write; 133 the transport's viewer read posts exactly the viewer query to `graphql`, returns the
viewer object, and refuses a response with errors beside data, a null viewer and a 503, with the
credential absent from the request, the argv and the error; 134 `identity_proof` absent parses as
`user`, `user` and `installation` parse, and `Installation`, `app`, an empty string and a boolean are
refused. Mutation controls stated before they ran: removing the field's default turned 134 and the
existing actor-row parse test red; accepting `app` as an alias turned 134 red.

## Amendment 26 (2026-11-28): reporting a refused push

**Status**: Accepted 2026-12-04 (#6834). The ADR's Accepted status and every amendment above stand unchanged.

After the exact preflight in Amendment 6 item 1 passes, `git.push` reads the porcelain status for
the requested destination ref. Two flags establish that this call did not move the ref. Both return
the existing error `remote_refused` with `domain_disposition: "not_committed"`. The response and
the receipt's result carry `refusal_case`, with one of these two values:

1. **`remote_rejected`**. The destination row starts with `!`, regardless of the push's exit status.
   The response's `remote_status_line` carries that single porcelain line, including the reason,
   after credential stripping. The stripper removes every occurrence of the credential this call
   used, and from any URL in the line everything between its `://` and the last `@` in the rest of
   the line. A userinfo holding an unencoded `/`, space or `@` goes whole, and the text between a
   URL and an unrelated later `@`, such as an address or a second URL's host, goes with it: the
   line cannot show where such a userinfo ends.
   Other output and stderr are excluded.
   Before stripping, the line loses the characters Amendment 15 removes (controls other than the
   row's own tabs, format characters, and the line and paragraph separators), and after stripping
   it is cut at 1,000 Unicode scalar values, a cut line ending with a space and `[cut at 1000 characters]`.
2. **`already_at_target`**. The destination row starts with `=` and the push exits zero. The preflight saw a different
   remote tip, so the remote reached the candidate between the check and the push. The call
   returns a refusal and omits `remote_status_line`. A preflight that already sees the candidate
   keeps its own existing `already_at_target` error.

Neither refusal writes a marker. Only the case joins the existing refusal data in the receipt.
The status line is response-only, including after stripping, and stays out of receipts and logs.
An unrecognized destination flag, a missing destination row, a `=` row with a nonzero exit, or an
unconfirmed outcome remains `remote_unknown` with disposition `unknown` and without either
diagnostic field. A successful
update or creation keeps the readback and marker rules of Amendment 6. The public, exhaustive,
`Copy` Rust type `RemoteError` and its variants stay as published.

Acceptance arms use a stand-in remote for all three cases:

137. A destination rejection returns `remote_refused`, `remote_rejected` and the stripped
     destination line with its reason. The receipt records the case and the disposition.
138. A destination already at the candidate after preflight returns `remote_refused` and
     `already_at_target`, without a status line. Both refusals settle as `not_committed`
     and leave the marker absent.
139. A rejection containing URL userinfo and the call's own credential as a bare string preserves
     the reason while removing both credentials from the response. The persisted receipt and logs contain neither
     credential nor the status line.

## Amendment 27 (2026-12-01): merging a published base into a branch

**Status**: Accepted 2026-12-02 (#7146). The ADR's Accepted status and every amendment above stand unchanged
except where this amendment names a sentence it replaces.

### The gap

A caller that works only through trees brings its base into a branch today by merging trees
elsewhere, outside khive, and committing the result with `git.commit` and `merge_parent`
(Amendment 14). A caller with no shell has nowhere to compute that merge except a hand procedure:
copy each side into a scratch store, run a three-way merge there, take conflicting paths back one
at a time, and commit what is left. Each step is a place to lose a hunk, and none of it is receipted.
Git computes the same merge in the repository without a working tree (`merge-tree --write-tree`),
so the surface can run it and record it in one call.

### A27.1 What this replaces

Three sentences kept local merge out of scope. For merging a published base into a branch, and for
nothing else, this amendment replaces them:

- "Known rough edges" above: "Local merge, rebase and tags stay out of scope, as in ADR-108." Merge
  of a published base is now in scope through `git.merge`; rebase and tags stay out.
- Amendment 14: "khive still runs no merge, rebase or conflict resolution." khive now runs a merge
  through `git.merge`. It still runs no rebase and resolves no conflict: a conflicted merge writes
  nothing and returns the conflicts to the caller.
- ADR-108's phase note listing `git.merge` among verbs out of scope for that phase. `git.pull`,
  `git.tag` and the other verbs that note lists stay out.

### A27.2 The verb

```
git.merge(repo, branch, expected_head, base, message, session_id?)
    -> {repo, sha, parent, merge_parent, git_tree, ref, receipt_id}
```

- `repo`, `branch` and `expected_head` follow `git.commit`'s tree form exactly: the allowlist row
  must grant write and name the branch, `expected_head` is 40 hex and must equal the branch's
  current head, and a mismatch refuses `expected_head_mismatch` before any merge is computed.
- `base` is 40 hex and passes the same three checks as Amendment 14's `merge_parent`, in the same
  order and with the same refusal codes: an existing commit object (`invalid_params`), the current
  tip of a ref under `refs/remotes` (`merge_parent_unpublished`), and not already in the history of
  `expected_head` (`merge_parent_already_merged`). A ref `git.fetch` writes for a pull request lives
  outside `refs/remotes`, so a fork's head cannot enter as `base`, which keeps ADR-108's rule that
  no branch is updated from a fork pull request without a human.
- `message` is required and follows `git.commit`'s message rules.
- `tool.check(actor, "git.merge")` is consulted before any git program runs. `git.merge` is a
  write verb: ADR-108 Amendment 2 item 2 already gives write to a verb its table does not name, and
  the implementation adds `git.merge` to that table's write list.
- The merge is `merge-tree --write-tree -z --messages <expected_head> <base>`, run in the
  repository with no working tree, no index and no hooks. Exit 0 is a clean merge and its first
  record is the merged tree.
- What the merge honours, so its result depends on the two commits and the repository's own
  configuration and nothing else. Attributes are read from `expected_head`'s tree
  (`--attr-source=<expected_head>`) and the repository's `info/attributes`, as a `git merge` on a
  checkout of the branch reads them; the clone's working tree is never consulted, and system and
  global configuration and attribute files are not read. The built-in merge drivers `text`,
  `binary` and `union` apply as git applies them. A merge driver the repository's configuration
  defines (`merge.<name>.driver`) is a program, so it never runs: each one is replaced with a
  program that fails, and every path whose `merge` attribute names it is reported conflicted with
  type `contents`. A driver whose name cannot be overridden on git's command line refuses
  `git_config` before anything is merged. Rename detection follows the repository's
  `merge.renames`, `merge.directoryRenames` and `merge.renameLimit`, with git's defaults where it
  sets none.
- A clean merge is committed with `commit-tree`, `expected_head` as the first parent and `base` as
  the second, author and committer from the actor's row as `git.commit` derives them, and the branch
  moves by the existing compare-and-swap with its receipt marker. The result carries the fields of
  a two-parent `git.commit` result that `git.reconcile`, `git.push` and the readers of commit
  results use (`sha`, `parent`, `merge_parent`, `ref`, `receipt_id`). In place of `tree`, which is
  a khive tree reference and which a merge never writes, it returns `git_tree`, the merged tree's
  git object id.
- A clean merge is always recorded as a two-parent commit, never a fast-forward, including when
  `expected_head` is an ancestor of `base`. The branch's first-parent line then shows each merge as
  one step, as Amendment 14 records one.

### A27.3 A conflicted merge

Exit 1 from `merge-tree` is a conflicted merge. The call refuses `merge_conflict` with
`domain_disposition: "not_committed"`: no commit is written and no ref moves. The tree objects
`merge-tree` wrote are unreferenced and left to git's own collection.

The refusal's detail, after its receipt id, is the JSON object `{count, conflicts}`. `conflicts`
holds one entry per conflicted path, `{path, type}`, with the type git reports for it (`contents`,
`add/add` for a path neither side had before, `modify/delete`, `binary`, the rename kinds and the
others `merge-tree` names; a path no message names is typed from the stages git left for it), and
`count` is its length. The list is every conflicted path, never a prefix: no count cap and no byte cap applies,
and if a transport limit ever forces one, the response says how many entries it holds and how many
the merge produced. The caller resolves on its own side (Amendment 14's path stays available for
that) or asks a human.

Any other exit status, or output that does not parse, refuses `git_failed` with disposition
`not_committed`: the ref move is the only write, and it has not run.

### A27.4 Toolchain

`merge-tree --write-tree` needs git 2.38 or later. The verb probes the configured program
(Amendment 12) for the option before it computes anything, and a program without it refuses
`unsupported_toolchain` with `toolchain.missing_capability: "merge-tree --write-tree"` in the
receipt, as `git.push` refuses a program without `reflog write`. The verb also probes for
`--attr-source` (`git --attr-source=<expected_head> version` must succeed) and refuses the same way
with `missing_capability: "--attr-source"`; this amendment states no git version for it. There is
no fallback to a working-tree merge.

### A27.5 Receipt

The receipt has kind `git.merge` and carries the inputs (`branch`, `expected_head`, `base`), the
policy decision id, and on success the new sha, its git tree id and both parents. A conflict refusal records the
count of conflicted paths and not the paths themselves, so a path name that reveals content stays
in the response.

### A27.6 What this does not do

It resolves no conflict, takes no strategy or strategy option, merges exactly two heads, and
never moves any ref except `branch`. It does not push. It adds no rebase, cherry-pick or tag.

### Acceptance

140. **Clean merge.** A base that touches files the branch does not: the new commit's parents read
     `expected_head` then `base`, its tree equals the tree `git merge --no-ff` produces in a scratch
     clone of the same two commits, the branch moves to it, and `git.reconcile` settles it by its
     marker.
     140a. **Attributes and drivers.** With `.gitattributes` in the branch's tree only (absent from the
     working tree) naming a `union` path, a `binary` path and a path whose driver the repository's
     configuration defines as a command that writes a marker file: changes to all three refuse
     `merge_conflict` listing the binary path as `binary` and the driver's path as `contents`, the
     union path is not listed, and the marker file does not exist. A base changing only the union
     path merges clean with both sides' lines.
141. **Conflict.** Both sides edit one line differently, one side deletes a file the other edits, and
     both add one path with different content: the call refuses `merge_conflict` with
     `not_committed`, the branch reads `expected_head`, and `conflicts` names the three paths with a
     distinct type each. A second fixture with more conflicted paths than any page size used
     elsewhere in the pack returns every one.
142. **Published base only.** `base` as a local branch tip only, as a commit reachable from a
     remote-tracking ref without being its tip, and as a ref `git.fetch` wrote for a pull request
     each refuse `merge_parent_unpublished`, with every ref unchanged and no credential resolved.
     `base` already in the history of `expected_head` refuses `merge_parent_already_merged`.
143. **Fast-forward shape.** With `expected_head` an ancestor of `base`, the result is a two-parent
     commit whose tree equals `base`'s tree.
144. **Expected head.** A stale `expected_head` refuses `expected_head_mismatch` and `merge-tree`
     never runs (a recording program wrapper sees no `merge-tree` argv).
145. **Policy.** A `deny` row refuses before any git program runs; with the check removed (mutation
     control) the same call merges.
146. **Toolchain.** A program wrapper that answers `merge-tree -h` without `--write-tree` refuses
     `unsupported_toolchain` naming the capability, with the branch unchanged and no process
     environment modified.
     146a. **Classifier.** The operation classifier's next version lists `git.merge` as a write, and
     every published verb total counts it.

Mutation expectations, stated before running: treating exit 1 as clean turns 141 red, because the
call then commits a tree holding conflict markers; dropping the remote-tracking tip check turns the
first three cases of 142 red while 140 and 143 stay green; letting an ancestor `expected_head`
fast-forward turns 143 red.

## Amendment 28 (2026-12-01): opening a pull request as a draft and marking it ready

**Status**: Accepted 2026-12-02 (#7146). The ADR's Accepted status and every amendment above stand unchanged
except where this amendment names a sentence it replaces.

### The gap

`git.pr_open` always opens a pull request ready for review. A caller that wants a pull request
visible before it asks for review, or whose repository defers its heavier checks until a pull
request leaves draft, has no way to open one as a draft, and nothing in the pack turns a draft
ready. Amendment 17 lists draft state among what its verbs do not cover; for draft state, and for
nothing else on that list, this amendment replaces that sentence.

### A28.1 `draft` on `git.pr_open`

- `git.pr_open` takes an optional `draft`, a boolean, default false. Any other JSON type, `null`
  included, refuses `invalid_params` before any platform request.
- With `draft: true` the create request carries `"draft": true`. With `draft` absent or false the
  request is unchanged from today, so every existing `git.pr_open` arm holds as written.
- The reply must report `draft` equal to what was asked. A reply that reports otherwise leaves the
  receipt unknown with `remote_response`: a pull request exists, in a state the caller did not ask
  for. The result gains `draft`.
- A platform that refuses a draft for the repository is reported as any refused open is.

### A28.2 `git.pr_ready`

```
git.pr_ready(repo, number, expected_head)
    -> {number, head_sha, draft, authority, receipt_id}
```

- Gated and credentialed as Amendment 17 item 3 gates `git.pr_edit` and `git.pr_close`, in the same
  order, and bound to `expected_head` the same way.
- Only the opener marks a pull request ready, unless the `git.pr_ready.others` policy row allows the
  caller, decided as Amendment 17 item 4 decides; `authority` says which evidence admitted the call.
- An open draft only. A closed or merged pull request refuses `pull_request_closed`; one that is
  already ready refuses `pull_request_not_draft` before any write. There is no successful no-op. A
  success means what the read and the reply show: the read before the call found an open draft at
  `expected_head`, and the reply shows the same pull request ready at that head. Neither shows
  that no other caller marked it ready in between.
- The platform has no REST call for this change, so the write is the GraphQL mutation
  `markPullRequestReadyForReview`, given the pull request's node id from the read. The GraphQL
  document is a fixed constant in the pack, and its only variable is that node id from the pack's
  own read, so no caller input reaches the query. The reply must
  show the same number, `isDraft` false and a head equal to `expected_head`. Otherwise the receipt is
  unknown with `remote_response`, or with `changed_head_mismatch` when only the head differs, as in
  Amendment 17 item 5.
- `git.reconcile` leaves a `git.pr_ready` receipt unknown, for Amendment 17 item 6's reason: anyone
  can mark a draft ready, so reading the pull request cannot show this receipt did it.
- It is a write. It writes a receipt and an audit row, ADR-108 Amendment 2 item 2's table lists it
  with the other pull request writes, and the operation classifier lists it with `git.pr_edit`.

### A28.3 What this does not do

It does not turn a ready pull request back into a draft, request reviewers, or change any other
field. It changes no existing verb's behaviour when `draft` is not sent.

### Acceptance

147. **Draft open.** `draft: true` sends `"draft": true` in the create request, the platform then
     reports the pull request as a draft, the result carries `draft: true`, and the receipt is
     committed. Control: the same call without `draft` sends a request with no `draft` key and the
     result carries `draft: false`.
148. **Shape.** `draft` given as a string, a number or null refuses `invalid_params` with no platform
     request.
149. **Reply mismatch.** A reply reporting a ready pull request to a draft request leaves the receipt
     unknown with `remote_response`.
150. **Ready.** The opener's `git.pr_ready` on its draft sends one `markPullRequestReadyForReview`
     mutation carrying the node id as a variable, the platform then reports the pull request ready,
     and `authority` is `platform_login`.
151. **Only a draft.** A ready pull request refuses `pull_request_not_draft` and a closed or merged one
     refuses `pull_request_closed`, each with no mutation sent.
152. **Opener.** A caller that did not open the pull request refuses `not_opener` with the decision on
     the receipt and no write; the same call succeeds once `git.pr_ready.others` allows it (control).
153. **Head and reply.** A stale `expected_head` refuses `expected_head_mismatch` with no write; a
     reply still reporting a draft, or another number, leaves the receipt unknown with
     `remote_response`; a reply whose head moved leaves it unknown with `changed_head_mismatch`.
154. **Reconcile.** `git.reconcile` returns a `git.pr_ready` receipt unchanged with no credential
     resolved and no platform request.
     154a. **Classifier.** The operation classifier's next version lists `git.pr_ready` as a write, and
     every published verb total counts it.

Mutation expectations, stated before running: removing the not-draft check turns 151's first case
red, because the mutation is then sent; sending `"draft": false` when `draft` is absent turns 147's
control red; dropping the opener check turns 152's refusal red while its control stays green.

## Amendment 29 (2026-12-02): reading a long discussion in parts

**Status**: Accepted 2026-12-02 (#7155). The ADR's Accepted status and every amendment above stand unchanged.

Adopted from a caller that bounds what one reply may carry. Under Amendment 22 one `git.issue` call
returns up to a thousand comments of any length, and the only way to keep that under a reply limit
would be to cut text, which Amendment 22 item 4 rules out. This amendment bounds the reply by whole
comments and lets the caller read the rest.

1. **A byte budget over whole comments.** One call returns at most 1,048,576 bytes of comment
   bodies, counted after cleaning, and the reply carries that number as `comments_budget_bytes`. A
   comment is returned whole or not at all: the comment that would take the total past the budget is
   left for the next call. A first comment larger than the budget is returned alone, whole. The issue
   body is not counted and is returned whole in every call.
2. **Resuming.** `git.issue` takes an optional `comments_from`, the zero-based index of the first
   comment to return, 0 when omitted; any value other than a non-negative integer refuses
   `invalid_params` before any platform request. The reply carries `comments_from` and
   `comments_next`, the index of the first comment not returned, or null when none is left. Passing
   `comments_next` as the next call's `comments_from` returns the following comment. The index is a
   position in the platform's listing, not a comment id: comments added between the calls follow it
   and are read with none skipped or repeated, but each comment deleted before the index moves the
   later ones down one place, and the resume then skips one comment for each deletion. Reading
   starts at the page that holds `comments_from` and skips the comments before it on that page, so
   a resume re-reads at most one page. The ten-page bound of Amendment 22
   item 3 counts from that page, and a call still costs at most twelve requests.
3. **`comments_truncated` says comments are missing.** It is true when `comments_next` is set:
   when the budget stopped the call, or when ten pages were read, the last of them full, and the
   platform's count is larger than the index reached. It is also true when the listing ends on a
   short page before the index reaches the platform's count: the count and the pages disagree,
   comments are missing, and `comments_next` stays null because no index resumes the read. This
   replaces the definition in Amendment 22 item 3. A call from the first comment that the budget
   does not stop gets the same value as before.

Acceptance arms added:

155. An issue with 150 comments of 10,000 bytes returns the first 104 after four requests, with
     `comments_next` 104 and `comments_truncated` true. The call from 104 returns the other 46 after
     three requests, the last the second page, with `comments_next` null. The two parts joined equal
     the 150 comments in order, and a call from 150 returns none with `comments_next` null.
156. Comments of one byte, 2,000,000 bytes and one byte come back in three calls, the large one
     alone and whole with `comments_next` 2.
157. Two comments of 262,144 two-byte characters fill the budget exactly and are both returned, and
     a following comment of Han characters comes back whole in the next call.
158. A negative, a string and a null `comments_from` each refuse `invalid_params` with no platform
     request. The 1,001-comment case of arm 108 also reports `comments_next` 1000, and the two-comment
     case of arm 107 reports `comments_from` 0, `comments_next` null and the budget.
159. Comments of one byte and 2,000,000 bytes return the first with `comments_next` 1. After a third
     comment is added, the call from 1 returns the large one and the call from 2 the new one, with
     `comments_next` null. After the first comment is deleted, the call from 1 returns the third
     alone: the large one moved to index 0 and is skipped.
160. An issue the platform counts 5 comments on, whose listing holds 3, returns the 3 in one page
     with `comments_next` null and `comments_truncated` true. The call from 3 returns none, with
     the same two values.

## Amendment 30 (2026-12-03): what a refused platform request said

**Status**: Accepted 2026-12-04 (#7207), ahead of its implementation. The ADR's Accepted status and every amendment above stand unchanged.

### The gap

The pack reads a 400, 401, 403, 404, 405, 409 or 422 answer to a platform API request, and a 400,
401, 403, 404, 410 or 422 answer to `git.check_log`'s redirect or download, as `remote_refused`,
and drops the answer. A caller gets the same words for a missing
permission, a pull request that already exists for the branch, a title the platform will not accept
and a repository that is gone, and cannot tell them apart without reading the platform some other
way. Amendment 26 reports what a refused push said; this amendment does the same for the platform's
API. It changes no classification: which answers are refusals, and which are `remote_unknown`,
`remote_unavailable` or `remote_rate_limited`, stays as it is.

### A30.1 What is kept

1. **The status.** A refusal of an API request keeps the HTTP status it came with. A `git.check_log`
   refusal at the redirect or the download keeps its status the same way.
2. **The platform's message.** When the body is a JSON object, the message is its top-level
   `message` string followed by each entry of `errors`: the entry's own `message` string, or for an
   entry without one its `resource`, `field` and `code` strings joined by spaces, or the entry itself
   when it is a string. The top-level message and the first entry are joined by a colon and a
   space, entries by a semicolon and a space. A string that is empty or only whitespace counts as
   absent and a value that is not a string is ignored, so with no top-level message the entries stand
   alone, joined the same way. A body that is not JSON, or holds none of these, gives
   no message, and the status stands alone. `documentation_url` and every other field of the body
   are not kept, and no response header is kept beyond the status.
3. **Cleaned, then redacted, inside the transport.** Cleaning takes three steps, in this order.
   First every whitespace character becomes a space, where whitespace is the Unicode White_Space
   property: tab, the line breaks, U+2028 and U+2029, the no-break space and U+3000 among others.
   Second the characters Amendment 15 removes from platform text (categories Cc, Cf, Zl and Zp) that
   remain are removed. Third each run of spaces becomes one space and spaces at either end are
   dropped. Removal comes before the collapse so that a removed character cannot leave a doubled or
   an outer space: `\u200B hello` cleans to `hello` and `a \u200B b` to `a b`. Accented and Han text
   is kept whole. A message that cleaning leaves empty is no message: the status stands alone and the
   receipt's `message` is null. Then three things
   are replaced with `[redacted]`: every occurrence, as defined below, of the credential the call used,
   where a call that used no credential has none to redact; any token in a
   shape the platform issues, a run of letters, digits and underscores that begins `ghp_`, `gho_`,
   `ghu_`, `ghs_`, `ghr_` or `github_pat_`; and the userinfo of any URL, the text after `://` up to
   an `@` that comes before any `/` or space. Redaction runs after cleaning, so a credential split by
   a character cleaning removes is whole again when it is matched. An occurrence is the credential's
   characters in a row in the cleaned text: a credential split by anything cleaning keeps, a space or
   a combining mark among them, is not matched, and this amendment does not claim it. Only then does the text leave the transport.
4. **Bounded, and the bound is reported.** At most 1,000 characters of the cleaned and redacted
   message are kept, where a character is a Unicode scalar value and the cut falls between two of
   them. `message_cut` is true when more remained, so a cut message never reads as the whole of what
   the platform said.

### A30.2 Where it goes

1. **The reply.** The error stays `remote_refused` with `domain_disposition: "not_committed"`, and its
   text gains `status <N>` and, when there is one, the message, after what it carries today. A write
   verb answers
   `remote_refused; receipt_id=<id>: status 422: Validation Failed: A pull request already exists for owner:branch.`
   and the read verbs (`git.pr_state`, `git.issue`, the two listings and `git.check_log`), which
   write no receipt, answer `remote_refused: status 404: Not Found`. A cut message ends with
   `[cut at 1000 characters]`.
2. **The receipt.** A write verb's receipt keeps its reason `remote_refused` and its result gains
   `remote_refusal`: `{status, message, message_cut}`, beside any field the verb had already put
   there. `message` is null when the platform gave none. Read verbs write no receipt and gain none.
   Amendment 26 keeps a push's status line out of the receipt because a porcelain line can carry a
   remote URL with its userinfo; an API refusal's message is the platform's description of the
   refusal, already cleaned, and the receipt is where an owner reads why a call failed after its
   reply is gone.
3. **Not after an effect.** A refusal read after the platform may already have acted leaves the
   receipt unknown, as today, with no `remote_refusal`: the message would describe the last request,
   not the outcome of the write.
4. **Not in logs or audit rows.** The audit row and the logs carry the reason as they do now.
5. **The type stays as published.** `RemoteError` keeps its variants and stays `Copy`, as Amendment 26
   requires. The status and message travel beside it, through transport methods added with default
   bodies that report no record, so a transport written against the published trait keeps compiling
   and its refusals read exactly as before.

### A30.3 What this does not do

It does not change which answers count as refusals, retry a refused request, follow
`documentation_url`, or widen who may read a receipt. A refused push stays under Amendment 26.

### Acceptance

161. **Message.** `git.pr_open` answered 422 with
     `{"message":"Validation Failed","errors":[{"resource":"PullRequest","code":"custom","message":"A pull request already exists for o:b."}]}`
     returns `remote_refused; receipt_id=<id>: status 422: Validation Failed: A pull request already exists for o:b.`
     The receipt is `not_committed` with reason `remote_refused` and `remote_refusal`
     `{status: 422, message: "Validation Failed: A pull request already exists for o:b.", message_cut: false}`.
162. **An entry without its own message.** `{"message":"Validation Failed","errors":[{"resource":"Issue","field":"title","code":"missing_field"}, "second"]}`
     gives `Validation Failed: Issue title missing_field; second`.
163. **Status alone.** `git.pr_close` answered 404 with an empty body, with a body that is not
     JSON, and with a message of only whitespace and U+200B, each returns `remote_refused; receipt_id=<id>: status 404`, with `message` null in the
     receipt.
164. **Cleaning.** A message holding the call's credential, a line break, U+202E and a bell character
     returns `[redacted]` where the credential was, one space for the break, and neither hidden
     character; a message in Han characters with accented Latin comes back unchanged.
     `\u200B hello` returns `hello`, `a \u200B b` returns `a b`, `a\u2028b` returns `a b`, and
     `\u200B \u200B` is no message.
165. **Bound.** A message of 5,000 characters returns its first 1,000 with `message_cut` true and the
     reply's `[cut at 1000 characters]`; one of exactly 1,000 comes back whole with `message_cut`
     false; one of 1,001 Han characters returns its first 1,000, each whole, with `message_cut` true.
166. **Reads.** `git.pr_state` on a pull request the platform answers 404 with
     `{"message":"Not Found"}` returns `remote_refused: status 404: Not Found`, and `git.check_log`
     on a log the platform answers 410 returns `remote_refused: status 410`.
167. **Unchanged answers.** A 500 to a write stays `remote_unknown`, to a read `remote_unavailable`, a
     spent allowance stays `remote_rate_limited` with its reset, and none of them carries a status or
     a `remote_refusal`. A transport that implements only the published methods still refuses
     `remote_refused` with no status and no record.
168. **A split credential.** A message holding the call's credential with U+200B inserted between two
     of its characters returns `[redacted]` where the credential was, and no part of the credential.
     The same credential split by U+034F is returned as sent: this amendment does not claim that form.
169. **A token the call did not use.** A message holding a token that is not the call's credential,
     in the platform's shape (`ghp_` followed by 36 letters and digits), returns `[redacted]` in its
     place.
170. **URL userinfo.** A message holding a URL whose userinfo is a name, a colon and a secret returns
     the URL with `[redacted]` between `://` and `@`, and the host and path unchanged.
171. **A head that does not exist.** `git.pr_open` answered 422 with
     `{"message":"Validation Failed","errors":[{"resource":"PullRequest","field":"head","code":"invalid"}]}`
     returns `remote_refused; receipt_id=<id>: status 422: Validation Failed: PullRequest head invalid`.
     Both this reply and 161's name 422, and the two differ.
172. **A credential that cannot reach the repository.** `git.pr_state` answered 403 with
     `{"message":"Resource not accessible by integration"}` returns
     `remote_refused: status 403: Resource not accessible by integration`.

Mutation expectations, stated before running: dropping the redaction turns 164 red; moving the
redaction before the cleaning turns 168 red while 164 stays green; dropping the token-shape rule
turns 169 red; dropping the userinfo rule turns 170 red; dropping the record from the receipt turns
161's receipt half red while its reply half stays green; reading the status from the wrong header
line turns 161, 163, 166, 171 and 172 red; cutting by bytes instead of scalar values turns 165's Han
case red.

## Amendment 31 (2026-12-03): narrowing what the pull request, issue and check reads return

**Status**: Accepted 2026-12-04 (#6900, #7062, #7063). The ADR's Accepted status and every amendment above stand unchanged.

Adopted from callers that run these reads on every pass. Under Amendment 23 a listing reads up to a
thousand rows when the caller wants the newest few; under Amendment 18 a log read returns two
hundred lines inline when the caller wants the last twenty, or only the reference; under
Amendment 15 a state read returns every check run when the caller wants the failed ones. Each read
gains one optional argument that narrows what comes back, and each keeps the counts that say what
was left out.

### A31.1 How many entries a listing reads

1. **`git.pr_list(repo, state?, limit?)` and `git.issue_list(repo, state?, limit?)`.** `limit` is an
   integer from 1 through 1,000, and 100 when omitted. Canonical dispatch keeps its existing
   normalization of exact whole-number JSON floats, so `100.0` is read as 100. Null, zero, a
   negative, a number past 1,000, a non-integral number, a string, a boolean, a list and an object
   each refuse `invalid_params` before any platform request. The default changes: a call
   naming no limit reads at most 100 entries, where Amendment 23 item 3 read up to 1,000.
2. **Pages.** A limit up to 100 is read as one page of that size. A larger limit is read in pages
   of one hundred from the first, the last page contributing only the entries the limit leaves.
   Reading stops at a page shorter than its size. When the limit ends exactly at the end of a full
   page, one more request for the single entry past the limit decides `truncated`, and an answer to
   it holding more than one entry refuses `remote_response`; otherwise the last page decides it.
   `truncated` is true exactly when the platform holds an entry past the limit. A call costs the
   repository request, one request per page and at most one more: two or three at the default,
   three for a limit of 150, and at most twelve at 1,000. This replaces Amendment 23 item 3's bound
   and request count; its order and page-size refusal stand.
3. **Entries, not rows.** The limit and `truncated` count entries as the platform returns them,
   before item 4 below drops repeated numbers and before Amendment 23 item 4 omits pull requests
   from an issue listing. A listing can therefore return fewer rows than its limit with `truncated`
   false.
4. **Each number once.** The pages are separate live reads, so an entry that moves between two
   requests can appear on both. Each number is returned once, the first row read for it kept. An
   entry that moves the other way between two requests is missed, and nothing in the reply says
   so: a listing is a series of reads, never a snapshot, and the verbs' help says that.
5. **Values the platform must not send.** A row whose `state` is not `open` or `closed`, or whose
   `created_at` or `updated_at` is not an RFC 3339 time, refuses `remote_response`. Such a value is
   never cleaned into one that would pass, and a valid time is returned as the platform sent it.

### A31.2 How many log lines come back inline

1. **`git.check_log(repo, check_run, tail_lines?)`.** `tail_lines` is an integer from 0 through
   200, and 200 when omitted. Canonical dispatch keeps its existing normalization of exact
   whole-number JSON floats, so `1.0` is read as 1. A negative, a number past 200, a non-integral
   number, a string, null and a boolean each refuse `invalid_params` before the policy decision
   and any platform request.
2. **What changes.** A positive value returns at most that many last lines under `tail`, still
   within 16 KiB cut at a character boundary, a final line break starting no line of its own, as
   Amendment 18 item 1 has it. Zero leaves `tail` out of the reply.
3. **What does not.** The log is read and stored as before, bounded by its end at the same byte
   cap, and `log`, `bytes`, `kept_bytes`, `total_bytes`, `complete`, `text_altered` and the run's
   own fields are returned for every value, zero included.

### A31.3 Which check runs come back

1. **`git.pr_state(repo, number, conclusions?)`.** `conclusions` is a nonempty list naming the
   platform's check-run conclusions: `action_required`, `cancelled`, `failure`, `neutral`,
   `success`, `skipped`, `stale` and `timed_out`, matched exactly and case sensitive. An empty list,
   a value that is not a list, null, a member outside that set (a status such as `in_progress`
   included) and a member that is not a string each refuse `invalid_params` before the policy
   decision and any platform request. A name given twice is accepted.
2. **Only the runs are filtered.** The filter applies to `checks.runs` after the read. A run that has
   not completed has no conclusion and is left out whenever a filter is given. `checks.counts` and
   `checks.total` describe every run read, so a filtered reply still says how many runs passed,
   failed or are pending. `checks.truncated` is true when the platform's total exceeds the runs
   read, never because the filter left runs out. In Amendment 15 item 4 both fields therefore
   describe the runs read rather than the rows returned; the two are the same when no filter is
   given, and that item's 500-run bound stands.
   `checks.conclusions` is the list as given, or null when the argument was omitted. Commit
   statuses and reviews are not filtered.

### A31.4 What this does not do

It adds no sort, search or cursor to the listings and does not read past the thousandth entry. It
does not filter commit statuses or reviews, does not change what a log read stores or its byte
caps, and writes no receipt for any of the four reads.

### Acceptance

173. **The default and its boundaries.** For each listing, with no `limit` and with `limit` 100 or
     `100.0`: 99
     entries return 99 rows after two requests, the repository and one page of 100, with
     `truncated` false; 100 entries return 100 rows after three, the third a request for one entry
     at position 101, with `truncated` false; 101 entries return the first 100 after three requests
     with `truncated` true.
174. **Limits between page boundaries.** For limits 1, 99, 101, 150 and 1,000, each listing of one
     entry fewer than the limit, exactly as many and one more returns numbers 1 up to the smaller of
     the count and the limit, in order, with `truncated` true for one more alone.
175. **Invalid limits.** Null, 0, -1, 1,001, the largest unsigned integer, `100.5`, `"100"`, true,
     a list and an object each refuse `invalid_params` for both verbs, with no platform request and
     nothing written.
176. **A repeated number.** A listing of 100 entries whose next page repeats number 1 and then adds
     number 101, read with `limit` 1,000, returns 101 rows after three requests, number 1 once with
     the first page's title, and `truncated` false. The same listing read with `limit` 101 returns
     100 rows, the repeat counted toward the limit, with `truncated` true.
177. **Values the platform must not send.** For each listing, a row with state `merged`, with state
     `open` followed by U+202E, with a `created_at` of `2026-11-20` or `2026-02-30T10:00:00Z`, with
     an `updated_at` followed by U+2066, or with a null `updated_at` refuses `remote_response`. A
     closed row with times `2026-11-20T10:00:00.125-05:00` and `2026-11-21T11:00:00+09:00` comes
     back with both times as sent and `text_altered` false (control).
178. **Arm 117 under a named limit.** Arm 117's listings, read with `limit` 1,000, keep its request
     counts, rows and `truncated` values.
179. **The inline tail.** On a log of 220 lines, `tail_lines` 1, `1.0`, 3 and 200 return that many last
     lines, and 0 returns no `tail`. Each call returns the same `log` reference, the same stored
     bytes, the same `bytes`, `kept_bytes`, `total_bytes`, `complete` and `check_run` as the call
     naming none, and asks the platform for the log under the same 8 MiB limit. The verb's published
     schema gives `tail_lines` as an integer from 0 through 200, default 200.
180. **Invalid tails.** -1, 201, 1.5, `"1"`, null and false each refuse `invalid_params`
     before any platform request.
181. **The conclusion filter.** With one completed run for each of the eight conclusions and one run
     in progress, a call with no filter returns all nine runs and `conclusions` null. A call naming
     each conclusion alone, and one naming `failure`, `timed_out`, `failure`, returns exactly the
     runs with those conclusions in the unfiltered order, echoes the list as given, and returns the
     unfiltered call's `counts` (with `in_progress` 1), `total` 9, `truncated` false, statuses and
     reviews. The verb's published schema lists the eight names with `minItems` 1.
182. **Invalid filters.** An empty list, `["unknown"]`, `["in_progress"]`, `["SUCCESS"]`, null, the
     string `"failure"` and `["failure", null]` each refuse `invalid_params` before any platform
     request.
183. **A filter past the read bound.** Of 620 successful runs, a call naming `failure` returns no
     runs, `total` 620, `counts` `{success: 500}` and `truncated` true.

Mutation expectations, stated before running: dropping the repeated-number check turns 176 red;
counting the limit after repeats are dropped turns 176's second half red; deciding `truncated` from
the filtered runs turns 181 red; filtering before counting turns 181 and 183 red; returning an empty
`tail` for zero instead of leaving it out turns 179 red; keeping the old thousand-entry default
turns 173 red; refusing exact whole-number floats turns 173 and 179 red; accepting a non-integral
number turns 175 and 180 red.

## Amendment 32 (2026-12-04): the Git tree a checkout or commit names

**Status**: Accepted 2026-12-04 (#7007). The ADR's Accepted status and every amendment above stand unchanged.

`git.checkout` and both forms of `git.commit` add `git_tree` to a successful reply. It is the
40-character lowercase hexadecimal Git object id of the root tree of the commit the reply names:
`commit` for a checkout and `sha` for a commit. The existing `tree` field still names a khive tree
manifest, and the two are not interchangeable. `git.merge` already returns `git_tree` with this
meaning (Amendment 27), so the name is the one in use.

For a checkout with `paths` (Amendment 24), `git_tree` names the complete root tree of the returned
commit. The manifest holds only the named entries, and the reply does not claim the manifest has
the content of the complete tree.

The value comes from the commit the call already captured or created. The call never resolves
`HEAD` again to find it. The same field joins the receipt's result and any audit result that
records that result. A stored receipt from before this amendment stays readable: a checkout that
reuses one derives the tree from the receipt's captured commit, does not require the field, and
does not rewrite the receipt.

There is no new input, verb, credential lookup, ref change, index change or worktree change. The
repository and tool-policy checks, the result bounds and the refusals of the existing verbs stand.

### Acceptance

184. A fresh, a reused and a path-selected checkout each return the root tree of their returned
     `commit`. The path-selected checkout's manifest holds only the named entries, and its
     `git_tree` equals the complete checkout's.
185. A one-parent and a two-parent tree commit, and the path-based commit form, return the root
     tree of the returned `sha`, and the stored result holds the same value.
186. Executable files, symlinks and an empty tree give Git's own tree id. A change to a file's
     content changes it; a change to only the commit message or author does not.
187. A stored checkout receipt with no `git_tree` can still be reused. Moving `HEAD` after the
     checkout captured its commit changes neither returned id. The ref, the index and the worktree
     are unchanged by reading the new field.

## Amendment 33 (2026-12-04): a failed fetch names its transport class

**Status**: Accepted 2026-12-04 (#7008). The ADR's Accepted status and every amendment above stand unchanged.
It is independent of Amendment 32 and returns no transport output.

### A33.1 The class and where it is recorded

`git.fetch` (Amendment 16) keeps its inputs and its `remote_unavailable` refusal. When the transfer
fails for a transport reason, the error detail also names `transport_class=<class>`, and
`http_status=<n>` when an HTTP status was observed, beside its receipt id, and the receipt result
adds a `transport` object:

```json
{ "transport": { "class": "http", "http_status": 503 } }
```

The class is one of `dns`, `connect`, `tls`, `http`, `auth`, `timeout`, `spawn`, `io` or
`unclassified`: failure to resolve the destination, to connect to it, to complete TLS, to get an
acceptable HTTP response, to authenticate, to finish within the existing timeout, to start the
child process, to perform local transfer I/O, or to classify the evidence there is. The issue's own
list (dns, connect, tls, http status, auth) is a subset of this set. A nonzero exit alone
establishes none of the first five classes.

`http_status` is present whenever the transport observed an HTTP status from 400 through 599,
whatever the class: a number, in the receipt's `transport` object and in the error's detail beside
`transport_class`, with no reason phrase, body or header. An observed 401 is class `auth` with
`http_status` 401, so a caller can tell it from a 403. A 403 is `http` with `http_status` 403,
unless the evidence also establishes an authentication failure, when it is `auth` with 403; a
generic permission refusal does not say which permission the credential lacks.

A timeout, a failed spawn and a local I/O failure are classed by the outcome itself, not by
reading text. For a nonzero child exit the classifier reads the existing bounded stderr. Evidence
that names no class, or names more than one, is `unclassified`. The class reports the transfer
that failed, not that the remote or the credential is unusable in general.

The `remote_ref_absent` and `objects_refused` refusals keep their reasons and carry no
`transport`. A successful fetch carries none. The disposition of each refusal is unchanged; a
transport class does not establish whether anything was written.

### A33.2 Bounds and compatibility

The child's stderr stays bounded at 64 KiB and the fetch timeout stays 300 seconds. Only the class
and an observed status leave the classifier. Diagnostic text, host names, URL userinfo,
credential values and local paths appear in neither the error nor the receipt, and no excerpt is
kept for `unclassified`. Amendment 26's stripped status line stays a push-only field.

`RemoteError` keeps its variants and stays `Copy`. The class is added at the transport seam by a
method with a default implementation that calls the existing fetch, so a transport written before
this amendment compiles unchanged; its `Unavailable` outcome is `unclassified`, and its other
outcomes keep their meaning.

The fetch still makes no second attempt, promotes no received object after a failed transfer or a
failed check, and leaves the destination ref unchanged on those failures. A timeout still ends the
child's process group. No destination, repository or credential override is added, and no policy
decision changes.

### Acceptance

188. Stand-in children produce each class and an unrecognised nonzero exit. The error and the
     receipt name the same class, and both carry `http_status` exactly when an HTTP status was
     observed. A 401 is `auth` with `http_status` 401; a generic 403 is `http` with `http_status`
     403.
189. Stderr that is not UTF-8, is over 64 KiB, or is ambiguous or contradictory does not leave the
     classifier as text; evidence that names no single class gives `unclassified`.
190. Evidence holding the call's credential, URL userinfo, a host name and a local path yields only
     the class and any observed status. No diagnostic text is stored.
191. A missing ref and a failed object check keep their refusal reasons and carry no `transport`.
     A successful fetch carries none.
192. A real spawn failure, I/O failure and timeout report their classes; the timeout ends the
     child's process group. Every failed transfer leaves the destination ref and the object store
     unchanged and makes no second attempt.
193. A transport that implements only the old fetch method compiles and runs; its `Unavailable`
     outcome is `unclassified`, and its other outcomes keep their meaning.

## Amendment 34 (2026-12-04): a diff's text inline

**Status**: Accepted 2026-12-04 (#7004). The ADR's Accepted status and every amendment above stand unchanged.

`git.diff(repo, input_kind, base, head, session_id?)` takes `inline?: boolean`, default `false`.
The input kinds `commits` and `trees`, the selectors, admission, receipts, the immutable blob
result and the summary are unchanged. An unknown key, a null or a non-boolean `inline` refuses
`invalid_params` before any Git or blob work. Omitting it, or passing `false`, gives the existing
reply exactly.

With `inline: true` the reply adds six members beside the existing result: `text` (a string),
`text_bytes` and `text_total_bytes` (integers), `text_truncated` and `text_altered` (booleans),
and `trust: "untrusted"`. `text` is the longest leading prefix of the cleaned complete diff, cut at
a UTF-8 character boundary, that fits in 16,384 UTF-8 bytes. An empty diff gives `text: ""`, both
counts zero and both booleans false. `text_bytes` is the byte length of the returned text,
`text_total_bytes` that of the complete cleaned rendering, and `text_truncated` is exactly
`text_bytes < text_total_bytes`.

The text is cleaned by the rules `git.check_log` already applies to terminal and hidden
characters: invalid UTF-8 is replaced, terminal escapes and hidden controls are removed, LF and TAB
are kept, a leading byte-order mark is removed and CRLF becomes LF. `text_altered` is true when
cleaning changes any byte of the original, a byte-order mark or a CRLF included; cutting alone
does not set it. The existing `diff` blob stays byte-exact and is the authoritative copy. Neither
the text nor its trust marker gives any instruction in it authority.

The 64 MiB bound on Git output and its `output_limit` refusal, the fixed diff options (no external
driver, text conversion, colour or rename detection), the policy and the receipt lifecycle of a
call that produces objects all stand. The cleaned bytes are counted in one bounded pass over that
output, with no second Git call. The successful receipt's result stores the same added members. An
older receipt that is reused still decodes, and no older result is rewritten. No line-range cursor
is added.

### Acceptance

194. An empty diff, a small one, one of exactly 16,384 bytes, one whose multibyte character
     crosses the boundary and a larger one each give the stated members. A binary-diff notice,
     invalid UTF-8 and terminal and control sequences are cleaned, and `text_altered` is checked
     apart from truncation.
195. The complete blob bytes and the numstat are equal with `inline` on and off. Omitted and
     `false` give the old shape, and an invalid `inline` refuses before any work. Output over
     64 MiB still refuses, and no worktree, index or ref changes.

## Amendment 35 (2026-12-04): a commit's parents and body, and ancestry

**Status**: Accepted 2026-12-04 (#7005). The ADR's Accepted status and every amendment above stand unchanged.

Every commit `git.log` returns gains `parents`: the full lowercase 40-character ids of its
parents in the order the commit object stores them, `[]` for a root. `git.log` takes
`body?: boolean`, default `false`; a null or non-boolean `body` refuses `invalid_params`. With
`body: true` each commit also carries `body`, with Git's `%b` meaning: the message after the
subject and its separating blank line, its remaining newlines kept and nothing cut from it.
Omitted or `false` gives the old reply plus `parents`. A body is asked for because at the default
limit of 100 every caller would otherwise carry every full message. The existing fields, the `ref`
echo, the optional literal `path`, `limit` (1 to 500, default 100) and the existing conservative
meaning of `truncated` are unchanged.

The requested ref is resolved once to a commit before the walk. Commit and message records are
read with byte-count framing, or another framing that cannot be misread, so a NUL or newline
inside a message never splits one record into several commits or shifts a field. A NUL that is
valid UTF-8 is kept as string data. Invalid UTF-8 or malformed framing refuses `git_failed`, and
the existing 64 MiB bound on Git output refuses `output_limit`. Nothing is cut silently, and the
subject keeps its meaning. Message text is untrusted repository data, never instructions. With
`body: true` the reply carries `trust: "untrusted"`. The body is the exact message text and is not
cleaned, so a message comes back whole; a caller that shows it on a terminal cleans it first.

`git.is_ancestor(repo, base, head)` is a new read with closed arguments. `repo` is the existing
configured repository selector. `base` and `head` are non-empty selectors that the checkout's
commit resolver accepts, each resolved once to a commit. The reply is exactly `{repo, gate, base,
head, is_ancestor}`: `gate` is the read gate object already in use, `base` and `head` are the
resolved lowercase ids and `is_ancestor` is a boolean. Equal commits give `true`. Exit 0 of
`merge-base --is-ancestor` is `true` and exit 1 is `false`. Any other exit, a selector that does
not resolve or does not name a commit, a timeout or a process failure is a refusal, never `false`,
and the existing resolver and process refusal classes stand.

Both use the existing repository read allowlist and their own `tool.check` policy, and
`git.is_ancestor` has its own registered read handler, schema and classifier entry. Neither uses a
credential or writes an operation receipt, and neither creates an object or changes a ref, the
index or a worktree. Numeric dispatch normalization is unchanged.

### Acceptance

196. Root, linear and two-parent commits give their parents in order. Empty, multi-line, Unicode
     and NUL-bearing messages come back whole with `body: true`, beside `trust: "untrusted"`, and
     are absent without it, and an
     invalid `body` refuses.
197. Malformed framing, invalid UTF-8 and output over the bound refuse. The old input and reply
     fields are unchanged.
198. Ancestry gives `true`, `false` for unrelated commits and `true` for equal ones. A missing
     object, an object that is not a commit and a process error other than exit 1 refuse. Moving a
     named ref after it was resolved does not change the compared pair. A denied policy refuses
     before Git runs.

## Amendment 36 (2026-12-04): opening an issue

**Status**: Accepted 2026-12-04 (#7060). The ADR's Accepted status and every amendment above stand unchanged.

`git.issue_open(repo, title, body, session_id?)` takes closed arguments. `title` is non-empty and
has no leading or trailing whitespace and no control character, the rule `git.pr_edit` applies to
a title. `body` is a string and may be empty. Neither holds a NUL. The existing 1 MiB bound on a
mutation's serialized input and the session id rules apply. Malformed or oversized input refuses
`invalid_params` before any credential or network use. There is no label, assignee, milestone or
branch parameter.

Admission follows the order of the pull request writes: the gate, closed arguments, the
repository in the configured write allowlist, this verb's `tool.check`, the HTTPS remote mapping,
the actor's own credential and account proof, and the configured repository's identity and
visibility. A local mapping refuses `remote_scheme`, an actor with no mapping refuses
`actor_unmapped`, and the existing policy and identity refusals stand. This is a write to the
repository: it names no branch and needs no branch pattern to match. The durable receipt and
intent are stored before the one POST.

Publishing rests on the caller's authorization and the existing gate and tool policy, as for
`git.pr_open` today. The verb adds no content scanner and no second approval, and the title and
body go to the platform exactly as given. A check of public text on writes to a public repository
is its own change (#7296), covering `git.pr_open`, `git.pr_edit`, `git.issue_open` and
`git.issue_comment` together.

One POST goes to the configured repository's issues endpoint. The reply is `{repo, slug, number,
url, state: "open", receipt_id}`, and the receipt keeps the same identity. Success is verified: a
positive number, a URL bound to the configured repository and that number, the open state, a
returned title and body equal to those sent (the platform answers an empty body as null, read as
empty, as for `git.pr_edit`), the verified author account and no pull request marker. A normalized
or unrelated object is not accepted as success.

A definite platform rejection is `not_committed` under the existing remote refusal classes. A
timeout, a lost response or an invalid one after a POST that may have taken effect is `unknown`.
Nothing retries on its own. A later issue with the same title does not establish that this call
made it, and does not settle an `unknown` receipt. Credential redaction, the response bound,
rate-limit reporting and the rule that no secret enters a receipt all apply.

### Acceptance

199. A successful open gives the stated fields and receipt, with an empty body too. Title and body
     validation and the input bound refuse before the POST, as do a denied, unlisted or read-only
     repository and a refusing policy.
200. A local mapping and actor, account, repository and visibility mismatches refuse. A malformed
     response, one for another repository and a pull request response are not success.
201. A stand-in server that creates the issue and loses its response sees exactly one POST, and
     the receipt is `unknown`, with no search by title to reconcile it. The pull request writes are
     unchanged.

## Amendment 37 (2026-12-04): list selectors, and commenting on and closing an issue

**Status**: Accepted 2026-12-04 (#7002). The ADR's Accepted status and every amendment above stand unchanged.

`git.issue` (Amendments 22 and 29) already reads an issue, a pull request's conversation
included, so no `issue_get` alias is added. Amendments 23 and 31 already list by state and limit.

`git.issue_list` takes `label?: string` and `git.pr_list` takes `head?: string`, each on that verb
alone. Omitting it gives the old reply exactly. A given selector is non-empty, at most 256 UTF-8
bytes and free of NUL, and the reply echoes it in a member of the same name. A null, a wrong type
or the other verb's selector refuses `invalid_params` before the network. `label` is one literal
label; a comma refuses, because the platform reads a comma as several labels. `head` is one branch
name in the configured repository, checked by the existing branch name validator, whose ASCII
character set and 255-byte limit are the tighter bounds for `head`; an owner or URL form from the
caller refuses. The platform's head filter is built from the verified repository owner and that
branch, each percent-encoded.

The selector is applied at the platform, before the existing pagination, newest created first.
Amendment 31's `limit` (1 to 1000, default 100), its bounds on raw entries read and peeked, and
its truthful `truncated` and pull request omission counts stand. Every returned row still has to
carry the requested label, or be a pull request whose head is that branch of the same repository;
a reply that does not refuses `remote_response`. Read admission, the shared allowance, the 8 MiB
response bound, field cleaning and the trust marker stand.

`git.issue_comment(repo, number, body, session_id?)` posts a comment on an issue. `number` is
positive, `body` is non-empty and free of NUL, and closed arguments, the existing number
normalization and the 1 MiB input bound apply. The target is read first and has to be an issue; a
pull request's number refuses `target_is_pull_request`. That limits the first slice to issues,
though the platform also takes comments on a pull request's conversation. One POST returns `{repo,
slug, number, comment_id, url, receipt_id}`. Success is verified: a positive comment id, a URL in
the configured repository and that issue, the author account, and a returned body equal byte for
byte to the one sent. Any admitted actor that the verb's policy allows may comment; it need not be
the opener.

`git.issue_close(repo, number, session_id?)` closes an issue. The target is read and has to be an
issue: a pull request's number refuses `target_is_pull_request`, and an issue already closed
refuses `issue_closed` with no PATCH. The caller must be the verified opener, or be allowed by the
separate policy row `git.issue_close.others`; otherwise the call refuses `not_opener`. Evidence of
the opener is the platform's author, or this actor's own successful `git.issue_open` receipt for
the same repository and number when there is one, recorded against the platform repository
(`slug`) the close resolves to. One PATCH sends `state: "closed"` and
`state_reason: "completed"`. The reply is `{repo, slug, number, state: "closed", state_reason:
"completed", authority, receipt_id}`. `authority` is exactly one of `{source: "platform_login"}`,
`{source: "issue_open_receipt"}` and `{source: "policy", policy: <the tool policy decision>}`.
The returned identity, state and reason are verified. No compare-and-set against
a stale state is claimed for this endpoint.

Each write applies, on its own, the admission order of the pull request writes: the HTTPS mapping,
the repository write grant, its own policy, the actor, account, repository and visibility proof,
and the durable intent before the change. No branch pattern is required of these writes to the
repository. A comment is published on the caller's authorization and the existing gate and tool
policy, with no content scanner and no further approval, whatever becomes of Amendment 36.

A definite rejection stays `not_committed`, an uncertain outcome after the request was sent stays
`unknown`, and nothing retries blindly. A later closed state or a similar comment does not prove
that this call caused it. The remote error classes, credential redaction, the response bound and
rate-limit reporting stand.

### Acceptance

202. A literal branch with a slash, and an encoded label with Unicode, select the right rows. A
     comma, an owner put into `head`, and a `head` the branch name validator refuses (one with a
     non-ASCII character, one of 256 bytes) refuse. Matches beyond one page, issue pages mixed
     with pull requests, and Amendment 31's exact bound and peek controls hold.
203. An issue target is accepted and a pull request target refused for both writes. The opener may
     close, another actor is refused, and the `others` policy row admits it. An issue already
     closed is not written. An `issue_open` receipt recorded against another platform repository
     is no evidence of the opener, while the same actor's receipt recorded against this one is
     (control).
204. A comment's returned body equals the one sent, and its identity is verified. A mismatched or
     lost response leaves one change and an `unknown` receipt. Listing, the issue read and the pull
     request writes are unchanged.

## Amendment 38 (2026-12-04): Actions runs, their jobs and a job's log

**Status**: Accepted 2026-12-04 (#6985). The ADR's Accepted status and every amendment above stand unchanged.
`git.pr_state` and `git.check_log` are unchanged.

All three verbs are reads with closed arguments under the existing repository read allowlist,
their own `tool.check`, the HTTPS mapping, the actor's credential, the verified repository
identity and visibility, and the shared remote allowance. None writes an operation receipt or
changes anything on the platform or in a local ref. Every reply has `repo`, the existing `gate`,
`slug`, `text_altered` (a boolean) and `trust: "untrusted"`. The 8 MiB bound on one API response,
the existing remote refusal and rate-limit classes, credential redaction and the absence of any
automatic retry stand. Positive ids and bounded counts use the existing number normalization,
whole-valued numbers included; a null or a non-integral value refuses `invalid_params` before any
request.

`git.runs(repo, workflow?, branch?, event?, status?, limit?)` lists workflow runs. `limit` is 1 to
100, default 20; `workflow` is a positive workflow id; `branch` and `event` are non-empty strings
free of NUL, at most 256 UTF-8 bytes. `status` is exactly one of `completed`, `action_required`,
`cancelled`, `failure`, `neutral`, `skipped`, `stale`, `success`, `timed_out`, `in_progress`,
`queued`, `requested`, `waiting` or `pending`; any other value refuses. The call reads the
repository's runs endpoint, or the workflow's when `workflow` is given, with the given filters and
the first page of `limit` rows. The reply adds `filters: {workflow, branch, event, status,
limit}`, an omitted filter echoed as null, `runs`, `total` from the platform's total count, and
`truncated`, true exactly when `total` exceeds the number of runs returned. Each run is `{id,
workflow_id, name, event, head_sha, head_branch, status, conclusion, created_at, updated_at,
run_attempt}`: positive ids and attempt, a lowercase 40-character `head_sha`, string `name`,
`event` and `status`, nullable string `head_branch` and `conclusion`, and RFC 3339 times. The
platform's order is kept, with no re-sorting and no cursor to older runs. A malformed or oversized
list, or a total smaller than the rows returned, refuses `remote_response`.

`git.run_jobs(repo, run_id)` reads the run once and keeps its positive `run_attempt`, then lists
jobs only from that attempt's jobs endpoint, 100 a page and at most ten pages, stopping at a short
page or at the reported total. The reply adds `{run_id, run_attempt, jobs, total, truncated}`,
`total` being the first page's total count and `truncated` true exactly when fewer jobs than
`total` are returned. A total that changes between pages, a repeated job id, a job of another run
or attempt, or a malformed link refuses `remote_response`; consistency is claimed only for the
pinned attempt. Each job is `{id, name, status, conclusion, created_at, started_at, completed_at,
queue_seconds, run_seconds, steps}`, and each step `{number, name, status, conclusion,
started_at, completed_at}`, with positive unique step numbers in the platform's order and every
step of each returned job. Names and statuses are strings, conclusions nullable strings, and times
nullable RFC 3339. Free text is cleaned by the existing read rules, and `text_altered` reports any
change.

A job's creation time is never invented. `created_at` is the job's own time when the endpoint
gives it, and null when it is absent or null. `queue_seconds` is `started_at` minus `created_at`
and `run_seconds` is `completed_at` minus `started_at`, in seconds with any fraction kept; each is
null when an operand is absent. A run's or a workflow's creation time is never put in its place. A
malformed time, or a present pair in reverse order, refuses `remote_response`. The platform's
documented job example has no `created_at`, so a reply without one gives no queue time in this
slice; that limit is accepted with it.

`git.job_log(repo, job_id, tail_lines?, grep?)` reads a job's log. `job_id` is positive,
`tail_lines` is 0 to 200, default 200, and `grep` is omitted or a non-empty literal substring free
of NUL, at most 256 UTF-8 bytes, never a regular expression. The job is resolved in the verified
repository and must be completed (`check_not_completed` otherwise), and its run and its check run
link are checked against the platform's job and check; a job id and a check run id are never taken
as interchangeable. The log is fetched by the existing job-log transport with its redirect, host
and credential safeguards, and stored cleaned and redacted. The reply adds `{job_id, run_id,
check_run_id, log, bytes, kept_bytes, total_bytes, complete, grep, matched_lines, match_scope:
"kept_log"}`, and `tail` only when `tail_lines` is above zero; an omitted `grep` is echoed as
null. `log` and the byte and completeness members keep their Amendment 18 meanings and the same
configured kept-byte bound (default 8 MiB, held between 1 byte and 64 MiB). Every matching line of
the cleaned kept log is counted, and the requested tail of the matches is returned within the
existing 16 KiB bound. Zero omits `tail` and still returns the log and the counts. `grep` never
changes the stored blob. No match gives an empty `tail` and a count of zero, and when `complete`
is false the counts never claim to cover discarded bytes.

When an Actions endpoint refuses authorization, the refusal evidence of these three verbs adds
`required_permission: "actions:read"`. It names what the endpoint requires, not a finding that a
403 or 404 proved which grant was missing. Status and rate-limit evidence stay, and a denial never
becomes an empty success. `git.check_log` still takes check run ids, keeps its Amendment 31 tail
behaviour and its refusals, and does not gain the member.

### Acceptance

205. A finished and a running run, each filter and each invalid value, the limit bounds and
     truncation give the stated replies.
206. A rerun racing the first read leaves the jobs pinned to the attempt observed. Several pages of
     jobs, a total that changes, a wrong run and a repeated id are handled as stated; every step is
     returned; nullable, invalid and reversed times; exact fractional queue and run seconds when
     every time is present.
207. A job id and a check run id that differ are told apart, and a wrong link refuses. Only a
     completed job is read. A 50-line tail, literal metacharacters in `grep`, zero, no match and a
     long log give their counts; redaction and the byte bounds hold.
208. A denied repository, or one outside the grant, refuses before any Actions read. An
     authorization failure names the required permission without inventing its cause.

## Amendment 39 (2026-12-04): deleting a closed pull request's remote branch

**Status**: Accepted 2026-12-04 (#7006). The ADR's Accepted status and every amendment above stand unchanged.
Amendment 21's `git.branch_delete` stays local only.

`git.branch_delete_remote(repo, name, expected, number, session_id?)` deletes a branch on the
remote. Its arguments are closed: `name` is a branch name the existing validator accepts,
`expected` a non-zero full 40-character commit id, read in lowercase, and `number` a positive pull
request number. The existing number, session and input size rules apply, and a null, zero or
malformed argument refuses `invalid_params` before any effect. The reply is `{repo, slug, ref,
from, pull_request: {number, state: "closed", merged}, receipt_id}`, where `ref` is
`refs/heads/<name>`, `from` equals `expected` and `merged` is a boolean.

This verb's gate and tool policy, and the branch pattern of the write allowlist, must pass before
any credential or network use; a branch outside the pattern refuses `branch_not_allowed`. The call
requires the configured HTTPS remote, the actor's own credential and account proof, and the exact
repository identity and visibility. It reads the repository and its default branch, the remote
branch's commit and protected flag, and the cited pull request. The default branch or a protected
one refuses `branch_protected`, a missing branch `remote_ref_absent`, and a different commit
`expected_remote_mismatch`. A read that goes unanswered or comes back malformed is a refusal.

The cited pull request must be closed, merged or not, with its head repository exactly the
configured one, its head ref exactly `name` and its recorded head commit exactly `expected`. An
open pull request refuses `pull_request_open`, and any other repository, ref or head refuses
`pull_request_head_mismatch`. Amendment 21's exact query for an open pull request at that head,
one row a page, runs too: an open pull request at that head refuses, and a row that does not match
refuses `remote_response`, never read as none. These checks are observed at admission; they are
not one transaction with the platform's pull request or protection state.

The durable intent and the observed closing evidence are stored before the one deletion attempt.
Deletion is a fixed Git push that only deletes, with an exact lease the server enforces on
`refs/heads/<name>` at `expected`. Its only permitted effect is the deletion: no forced update, no
creation, no remote or refspec from the caller, no wildcard, hook or credential helper extension.
A read followed by a REST delete is not enough, because it does not compare the commit. This
extends Amendment 2's fixed lease to deletion in this verb only; `git.push` keeps its create and
fast-forward only meaning.

A remote that moved between the read and the deletion keeps its new tip. A verified
acknowledgement of the matching deletion commits the receipt. A definite rejection stays
`not_committed` with the existing transport or platform reason, and an uncertain outcome after
sending stays `unknown`; nothing retries blindly. A reconcile may report `ref_absent`,
`ref_at_expected` or `ref_moved`, but absence or the current state alone does not settle an
`unknown` deletion. Local branches, remote-tracking refs, the index and worktrees are untouched,
and no local cleanup rides with the remote effect.

### Acceptance

209. Merged and closed unmerged pull requests both admit the deletion. An open cited pull request
     or an open one at the same head, a pull request from a fork or of another branch, and a
     recorded head that differs refuse.
210. A missing, moved, default or protected branch, unavailable or malformed platform evidence, and
     a branch outside the grant refuse.
211. A remote move injected just before the lease is checked leaves the new tip, with no deletion
     acknowledged. A lost acknowledgement after the effect leaves one deletion attempt and an
     `unknown` receipt, and absence during a reconcile does not claim the deletion.
     `git.branch_delete` and `git.push` keep their behaviour.

## Amendment 40 (2026-12-04): applying a commit range to another commit as a tree

**Status**: Accepted 2026-12-04 (#7003). The ADR's Accepted status and every amendment above stand unchanged.
It is a first slice, for regular text files. Amendment 27's `git.merge` is unchanged and is not
this operation.

`git.apply(repo, base, head, onto, session_id?)` takes closed arguments; each selector is one the
checkout's commit resolver accepts, resolved once to a commit. It applies the net change from
`base` to `head` to `onto`, not a replay commit by commit, and creates no commit. The reply is
`{repo, base, head, onto, tree, git_tree, receipt_id}`: the resolved lowercase commit ids, the
complete resulting khive manifest in `tree` and its exact Git root tree id in `git_tree`. An empty
net change returns `onto`'s tree unchanged, through the same receipt lifecycle as an object read.

It uses the existing repository read allowlist, its own tool policy and the receipt model that
checkout and diff use for calls that produce objects. It needs no credential and no branch write
grant. The work happens in separate object and index storage with the configured, hardened Git
executable, and no caller's ref, working tree or index changes. No merge driver, external diff,
text conversion, rename detection or hook of the caller's runs. Result objects and manifests may
be created, as for checkout and diff, but no partial result is returned.

This slice handles additions, deletions and edits of regular UTF-8 text files without NUL, with
modes 100644 and 100755. An edit needs the same mode at `base` and `head`, and that mode in `onto`.
An added path must be absent from `onto` and takes `head`'s mode. A deletion needs `onto`'s whole
file and mode equal to `base`'s. A changed symlink or submodule, a file that is not UTF-8 or holds
a NUL, a change of mode alone and a change of the executable bit refuse `unsupported_patch_kind`
with the literal path. Paths the range does not change keep `onto`'s entries, under the existing
admission of a complete manifest, and no new form for submodules or paths is added. With rename
detection off, a rename is its deletion and addition. This slice does not claim binary or mode
support.

For an edit, hunks with three lines of context are derived from the captured `base` and `head`,
and every context and deleted line of each is compared byte for byte at its stated position in the
original `onto` file. Earlier hunks of the same change may shift output positions by the lines
they add or remove; searching other input positions, or dropping any context, is not allowed. A
hunk's stated position is its `old_start` in `base`, read as the same line number in `onto`: no
offset is derived from differences between `base` and `onto`, so an edit in `onto` that adds or
removes lines above a hunk makes that hunk refuse. An insertion with no old lines uses its exact
stated boundary, within bounds and with its surrounding context unchanged where the hunk gives some. Whether a file ends in a newline is kept exactly. The
change is applied only after every hunk and path has passed, and offset and fuzz are never left to
`git apply` defaults.

The first hunk that fails refuses `patch_conflict`. The receipt keeps `result.conflict` as `{path,
hunk, old_start, old_count, reason}`, and the refusal text names the path (JSON-quoted), the hunk,
the reason and the `receipt_id`. `hunk` counts from 1 within its file, and paths and hunks are
taken in byte order of path and source order of hunk. `reason` is exactly `context_mismatch` when
required bytes differ, `position_out_of_range` for a location that is not valid, or
`path_state_mismatch` when an addition, deletion or mode precondition fails; for such a
precondition with no text hunk, `hunk`, `old_start` and `old_count` are all 0. An unsupported
change keeps `result.unsupported` as `{path, kind}` on the receipt, with `kind` exactly one of
`mode`, `symlink`, `submodule`, `non_utf8` and `binary`, and the refusal text names the path, the
kind and the `receipt_id` beside `unsupported_patch_kind`. No line of source text is echoed. A hunk that would match at a
shifted position gets `context_mismatch` or `position_out_of_range`, with no search to find the
shift.

The 64 MiB bound on diff output, the 64 MiB bound on one blob and the 8 MiB bound on a manifest
stand with their existing refusal classes. An unsupported kind, a malformed patch, a selector that
does not resolve or any bound refusal exposes no result tree and leaves the caller's refs, index
and worktree untouched. Input validation uses the existing session and selector rules, and no
approval step or external patch program is added.

### Acceptance

212. A clean application gives a Git tree equal to an expected tree built independently. Edits in
     `onto` that the range does not touch are kept: in paths the range does not change, and within a
     changed file where they leave every hunk at its stated position. Several hunks, earlier ones adding or removing
     lines, a file without a final newline, an addition, a deletion and an empty range apply.
213. A hunk shifted by one line with otherwise equal context refuses, as does a context line that
     ordinary fuzz would drop, while the exact position succeeds. A missing or existing path for an
     addition or deletion, a mode change, binary or NUL content, a symlink or submodule and
     malformed UTF-8 refuse with the path.
214. Hostile literal path names, an output over a bound and a failure at the last hunk leave refs,
     index and worktree unchanged and expose no partial tree. The receipt and reply ids and the
     blob and manifest digests are checked independently.

## Amendment 41 (2026-12-06): screening text before a public repository write

**Status**: Accepted 2026-12-06 (#7296), ahead of its implementation. The ADR's Accepted status and
every amendment above stand unchanged. The policy format, empty configuration behavior and treatment
of `internal` below are accepted choices.

### A41.1 Scope and the existing receipt boundary

This amendment covers the supplied `title` and `body` of `git.pr_open`, supplied changed fields
of `git.pr_edit`, the `title` and `body` of `git.issue_open` (Amendment 36), and the `body` of
`git.issue_comment` (Amendment 37). It changes their public-text rule together. It adds no write
verb, caller parameter or additional approval. Existing title/body admission and the 1 MiB
serialized mutation-input bound stand. An omitted edit field stays omitted from readback and screening. An empty body keeps the
existing meaning for the verb that admits it.

The current `handle_remote` constructs and inserts an `Unknown` receipt before the account and
repository identity reads. Its `safe_inputs` includes supplied title and body. Consequently, a
screen placed only before the platform POST or PATCH would still retain refused text in that
earlier durable receipt. Renaming that row an attempt does not remove the retained text.

For these four verbs, no supplied title or body becomes durable before authenticated repository
identity and visibility have been verified, the normal verb authority checks have passed, and
the applicable screen has passed. This includes a receipt's initial inputs and any intermediate
intent update. The existing requirement to persist an intent before a platform mutation remains.

### A41.2 Host-admin rules and bounded matching

**Configuration choice.** The host administrator may supply `public_write_rules` in the
trusted Git write startup configuration. It applies to every configured public repository.
Repository-local automatic configuration discovery, repository contents and metadata, and request
arguments cannot supply, replace or relax these rules. The host selects a trusted startup configuration independently of repository-local automatic
discovery. This adds no repository or caller exemption.

The list contains at most 64 rules. Each rule requires `id`, `fields` and `contains` and may
include `ascii_case_insensitive`.

- `id` is unique in the list, 1 to 64 ASCII bytes, starts with a lowercase letter, and contains
  only lowercase letters, digits and underscore. It is the stable identifier reported on refusal.
- `fields` is a nonempty list drawn from `title` and `body`, without duplicates.
- `contains` is a nonempty literal UTF-8 string, at most 1,024 bytes and without NUL. Total
  literal bytes across the list are at most 64 KiB.
- `ascii_case_insensitive` is a boolean that defaults to `false`. When `true`, comparison
  folds ASCII letters only. Non-ASCII characters compare as their original UTF-8 bytes.

The default search is case-sensitive substring equality on the exact outgoing string, without
trimming, normalization or rewriting. The per-rule ASCII option handles names with several case
spellings within the 64-rule limit. A rule performs at most one substring search per supplied field
it names. There are no regular expressions, scripts, external lookups or generated matches. The
existing input and rule limits apply in both modes. Scan title before body and rules in configuration
order. Report only the first match. Rules are validated before accepting calls and remain fixed
for that server configuration. Ordinary configuration validation rejects malformed, unknown,
duplicate or over-limit fields. Diagnostics do not echo rule literals.

**Default choice.** An absent list and an explicitly empty list both mean no screening
rules, preserving existing deployments. A configured malformed list never becomes an empty list
through a fallback. Effective rules participate in the existing server configuration identity;
changed rules require the corresponding server configuration to be selected before they apply.

The startup configuration report includes the number of effective public-write rules as its
only screening-specific value. Both absent and empty lists report zero. This lets operators
detect a missing intended rule list before any public write. The count excludes rule
identifiers and literals from the report.

### A41.3 Verified visibility and order

The existing Gate, closed arguments, repository allowlist, per-verb tool policy, HTTPS mapping,
credential and account proof retain their order and refusals. Verify the platform repository's
exact slug and visibility against the configured repository before using visibility for the
screen. A caller's label or configured expectation without that platform proof is insufficient.
Missing, malformed or mismatched platform identity or visibility keeps the existing refusal.

Apply the normal verb-specific authority and target checks before screening: the head binding
for PR opening, expected head and opener or existing alternate authority for PR edits, and the
actual issue target for issue comments. Reuse that checked identity and target for the outgoing
request. Screening does not authorize a caller or replace those checks.

Only verified `public` visibility invokes the configured rules. **Visibility choice:**
`internal` follows the existing nonpublic path, alongside `private`. Their outgoing text,
authority, response verification and outcome handling remain
unchanged. For a public call that passes, send the supplied text byte for byte through the existing
POST or PATCH and preserve its verified success shape.

A text-free attempt receipt may retain the existing receipt identifier and established request
and identity metadata while those checks run. It contains no title or body. Once all checks and
the applicable screen pass, the existing publication intent may retain the admitted text and must
be durable before the platform mutation. A refusal finalizes the same receipt as refused. A failed receipt write retains the existing refusal-to-send behavior.

### A41.4 Refusal and retained evidence

A matching rule gives a definite local refusal, `public_text_refused`, with the existing typed
`not_committed` disposition and the existing receipt identifier. Its only content-screening detail
is `{rule_id, field}`, where `field` is `title` or `body`. The reply and receipt agree on both.
Established identity metadata may remain: the verb, actor, repository, verified slug, target
number or head where already established, session and receipt identifiers, and policy evidence.
No platform publication intent containing text or platform mutation is written for this refusal.

Neither the reply nor retained receipt, audit or log evidence contains submitted title/body,
matched text, rule literals, offsets, excerpts or a transformed copy of the payload. Existing
credential redaction remains. Amendment 30 `remote_refusal` evidence, platform status and
network-step labels remain reserved for confirmed remote refusals. A later genuine platform refusal keeps its
existing typed evidence. A timeout, lost response or invalid response after a request may have
taken effect remains `unknown`, and nothing retries automatically.

### Acceptance

215. Each of the four verbs, against a verified public repository with an applicable synthetic
     rule, refuses a match with the same rule ID and field in reply and receipt and no platform
     mutation. Inspect initial and intermediate receipt writes as well as final rows, audit and
     logs: none retains the submitted text or rule literal. The original early `safe_inputs`
     insertion must fail this control even if a later update removes the text.
216. Public clean text and the same matching text in verified private and internal repositories
     preserve exact outgoing bytes and the existing success and receipt shapes. Exercise title-only
     and body-only PR edits, omitted fields and every admitted empty-body case.
217. A denied verb, unlisted or read-only repository, refusing tool policy, account mismatch,
     repository or visibility mismatch, stale PR head, unauthorized edit and PR-as-issue target
     keep their earlier refusals and make no publication. Configured-public without matching
     platform proof cannot produce a content-screening refusal.
218. Absent and empty rules follow the stated default. Malformed rules, duplicate IDs or fields,
     unknown fields, empty literals and every over-limit case fail configuration validation. Exact
     limits pass. The same differently cased ASCII text matches when the optional flag is true
     and gives a clean result when the flag is false. With the flag true, uppercase and lowercase
     forms of a non-ASCII letter remain distinct. Deterministic first-match selection is covered.
219. Repository-local and request-supplied attempts to change the rule list do not alter the
     effective host policy. A valid host rule change changes configuration identity. Matching
     reads no repository files and makes no network calls.
     The startup report has a zero count for absent or empty rules and the exact nonzero count
     for a configured list. Its only screening-specific value is the count, with neither rule
     identifiers nor literals.
220. The durable admitted-text intent precedes the one platform mutation. A receipt-write failure
     prevents that mutation. A lost or invalid post-send response still yields `unknown`, and a
     definite platform refusal retains its prior status and diagnostic behavior.
221. Two disposable controls independently bypass the screen and place it after the first
     text-bearing intent. The first fails the public no-write assertion; the second fails the
     intermediate durable-text assertion. Both use inert synthetic fixtures.

## Amendment 42 (2026-12-06): bringing a pull request's head up to date with its base

**Status**: Accepted 2026-12-06 (#7523), ahead of its implementation. The ADR's Accepted status
and every amendment above stand unchanged.

A client with no shell whose pull request has fallen behind its base can rebuild the merge as a
tree (Amendments 14 and 27) and push it, but only to a branch its push allowlist names. The
platform can itself merge the base into a pull request's head branch. This amendment admits that
one platform act. A push of local commits to a pull request's head branch is not covered: it stays
a push, admitted per branch by the push allowlist.

1. **`git.pr_update_branch(repo, number, expected_head, session_id?)`.** `number` is positive and
   `expected_head` is a full 40-hex commit id; arguments are closed and the existing number
   normalization applies. A committed call returns `{repo, slug, number, previous_head, head_sha,
   base_sha, authority, receipt_id}`.
2. **The platform act.** One `PUT repos/<owner>/<repo>/pulls/<N>/update-branch` with the body
   `{"expected_head_sha": <expected_head>}` and nothing else. The platform's REST reference
   ("Update a pull request branch", API version 2022-11-28) documents that this merges the base
   branch's head into the pull request's head branch, lists `202 Accepted`, `403 Forbidden` and
   `422`, and answers `422` when `expected_head_sha` is not the pull request's head. It does not
   say what a conflict between base and head answers. The verb asks for no rebase and names no
   merge method.
3. **Admission.** The order and gates of `git.pr_edit` (Amendment 17 item 3) apply: arguments, the
   repo-only allowlist match, `tool.check` for the verb, the repository mapping, the dispatching
   actor's credential, the platform account, the repository's name and visibility, then the pull
   request read. A local mapping refuses `remote_scheme` before any credential is resolved. On the
   pull request read, a closed or merged pull request refuses `pull_request_closed`, a head other
   than `expected_head` refuses `expected_head_mismatch`, and a head branch in another repository
   (the platform's head repository is not the configured one) refuses `head_in_fork`, each before
   any write. The caller must be the opener, by platform login or by a `git.pr_open` receipt for
   this repository and number, or be allowed by the policy row `git.pr_update_branch.others`;
   otherwise the call refuses `not_opener`. `authority` is one of `platform_login`,
   `pr_open_receipt` and `policy` with the policy decision, as in Amendment 17 item 4. No branch
   pattern is required: the head branch belongs to the pull request, not to the caller's push
   allowlist.
4. **A 202 is accepted, never committed.** The receipt's intent is durable before the `PUT`. On a
   `202` the receipt stays `unknown` and the verb re-reads the pull request with `GET` at 1, 2, 4,
   8 and 15 seconds after the reply, five reads over 30 seconds at most, and stops at the first
   read whose head is not `expected_head`. When no read shows a moved head, the call answers
   `unknown` with `head_not_moved`, the receipt id and the head it last read; the receipt is never
   committed by this call. A `2xx` other than `202` is `unknown` with `remote_response`.
5. **Verified by parents.** On the first read that shows a new head, the verb reads that commit.
   The receipt is committed only when the commit has exactly two parents, the first
   `expected_head` and the second the base commit that same pull request read reports. One
   parent, three, either parent different, or a commit read that fails leaves the receipt
   `unknown` with `parents_mismatch`, carrying the new head, that base commit and the parents read.
   A head moved by someone else's push between the `PUT` and the read lands here, not as a
   success. The platform's reference does not say that the pull request's reported base is the
   base branch's tip at the merge. One live trial covers the case where the two were equal before
   the call: on a scratch pull request three commits behind its base, the `PUT` answered `202`
   with no sha, and five seconds later the new head's parents were the expected head and the
   reported base, in that order. A base branch that moved after the pull request was opened, where
   the reported base can lag the tip, is not covered by that trial; there the check stands as
   written and fails toward `unknown`, never toward a false commit.
6. **A refusal changes nothing.** Any `422`, whatever its cause, is a definite refusal:
   `remote_refused`, `not_committed`, with the platform's status and message carried as
   Amendment 30 states. A `403`, and every other status Amendment 30 reads as a refusal, is
   handled the same way. A conflict the platform refuses with a `422` ends here; a conflict it
   accepts with a `202` and never applies ends as `unknown` with `head_not_moved` under item 4. A
   timeout, a lost reply or any other answer after the `PUT` was sent is `unknown`. Nothing
   retries, and no second `PUT` is sent.
7. **`git.reconcile` leaves it unknown.** A head that moves later can be anyone's push or update,
   so a later read cannot show that this receipt caused it. Reconcile returns the receipt
   unchanged without resolving a credential or touching the platform.
8. **A write.** It writes a receipt and an audit row, the operation classifier lists it with the
   pull request writes at its next version, and every published verb total counts it. It sends no
   title or body, so Amendment 41's screen does not apply.

What this does not cover: updating by rebase, pushing local commits to a pull request's head,
updating a head in a fork, and waiting for the checks the new head starts.

### Acceptance

222. The opener's call sends one `PUT` with exactly `expected_head_sha`. After the `202`, a re-read
     shows a new head whose two parents are `expected_head` and the reported base commit; the
     receipt is committed with `authority` `platform_login`, and the result names
     `previous_head`, `head_sha` and `base_sha`.
223. A caller that did not open the pull request refuses `not_opener` with no `PUT`, and the same
     call succeeds once `git.pr_update_branch.others` allows it, naming that policy row (control).
     A caller whose login is not the author is admitted by its `git.pr_open` receipt.
224. A closed or merged pull request, a stale `expected_head` and a head in another repository
     refuse `pull_request_closed`, `expected_head_mismatch` and `head_in_fork`, each with no
     `PUT`. A zero number, a short commit id and an unknown argument refuse `invalid_params` with
     no platform request.
225. A `202` followed by five reads of the unchanged head answers `unknown` with `head_not_moved`
     after exactly five reads, and the receipt is not committed. A head that moves on the third
     read stops the reads there.
226. A new head with one parent, with three, with a first parent other than `expected_head`, with a
     second parent other than the reported base, and a failing commit read each leave the receipt
     `unknown` with `parents_mismatch` and the shas named. The correct two parents commit
     (control).
227. A `422` carrying a conflict message, a `422` for a moved head and a `403` each refuse
     `remote_refused`, `not_committed`, with the status and message carried.
228. A conflict answered `202` whose head never moves is `unknown` with `head_not_moved`. A lost
     reply after the `PUT` is `unknown`. No arm sends a second `PUT`.
229. `git.reconcile` returns an unknown receipt unchanged with no platform request and no credential
     read. A local mapping refuses `remote_scheme` with no credential read. The classifier lists the
     verb as a write and every published verb total counts it.

## Amendment 43 (2026-12-07): reading the check runs at a commit

**Status**: Accepted 2026-12-07 (#7557), ahead of its implementation. The ADR's Accepted status
and every amendment above stand unchanged. `git.pr_state` and `git.check_log` are unchanged.

Adopted from a real caller (#7556). `git.check_log` reads a check run by the id `git.pr_state`
returns, and `git.pr_state` lists only the runs at a pull request's head. A job that runs only on a
push to a branch, such as a measurement on the default branch after a squash merge, runs on a
commit that no pull request names, so its check run has no id a caller can reach. Amendment 38's
`git.runs` lists workflow runs, not check runs, and gives no id `git.check_log` takes. This
amendment adds the one read that does.

1. **`git.check_runs(repo, commit?, branch?, conclusions?)`.** Exactly one of `commit` and
   `branch` is given. `commit` is a full 40-character hexadecimal commit id in either case, and
   the reply names it in lowercase. `branch` is one branch name in the configured repository,
   checked by the existing branch name validator, the bound Amendment 37 gives `head`; its
   character set needs no escaping in a request path. `conclusions` is Amendment 31's filter
   (A31.3 item 1), with the same names and the same refusals. Both or neither of `commit` and
   `branch`, a commit id that is short or not hexadecimal, a branch the validator refuses, null for
   any argument and an unknown argument each refuse `invalid_params` before the policy decision and
   any platform request. The reply is `{repo, gate, slug, commit, branch, checks, text_altered}`:
   `commit` is the id whose runs were read and `branch` is the name as given, or null.
2. **Gated and credentialed like `git.pr_state`.** The order is Amendment 15 item 2's: arguments,
   the repo-only allowlist match, `tool.check` for the verb, the repository mapping, the
   dispatching actor's credential, the platform. A local mapping refuses `remote_scheme` and a
   caller with no actor row refuses `actor_unmapped`, each before any credential is resolved. The
   repository's name and visibility are compared with the configured row before anything else is
   read, and a difference refuses `repository_identity_mismatch`.
3. **A branch is resolved once.** With `branch`, the call reads
   `GET repos/<owner>/<repo>/git/ref/heads/<branch>`, the endpoint that answers an exact name and
   never a prefix. The reply must name `refs/heads/<branch>` exactly and an object of type `commit`
   with a 40-character hexadecimal id; anything else refuses `remote_response`. A branch the
   platform does not hold is the platform's refusal. The runs are then read at that id and the
   reply's `commit` names it, so a branch that moves after the read is not followed.
4. **The runs, as `git.pr_state` reads them.** `checks` has the members and meanings of Amendment
   15 item 4 and A31.3 item 2, with `head_sha` the commit read: the platform's latest run per name,
   at most 500 read in pages of 100, `total` the platform's count, `truncated` true when that count
   exceeds the runs read, `counts` over every run read with an unfinished run counted under its
   status, and `conclusions` the filter as given or null. A run that has not completed has a null
   `conclusion`. Names are cleaned as Amendment 15 item 7 states, and `text_altered` says whether
   any returned string changed. Commit statuses and reviews are not read.
5. **Empty is not absent.** A commit with no check runs answers `runs` empty and `total` 0. A commit
   the platform does not hold is the platform's refusal, `remote_refused` carrying its status and
   message as Amendment 30 states, never an empty list.
6. **A read.** Every platform request is a `GET`. The verb writes no receipt and changes nothing on
   the platform or in a local ref; the policy decision row `tool.check` writes is the only row it
   stores, as for `git.pr_state`. The operation classifier lists it with the reads at its next
   version, it counts against the request allowance `git.pr_state` uses, and every published verb
   total counts it. A call costs the repository request, one more for a branch, and one per page:
   two to seven requests.

`git.check_log` takes the returned ids unchanged.

What this does not cover: commit statuses, a run's workflow or the event that started it, runs at a
tag or at an abbreviated id, and following a branch that moves.

### Acceptance

230. On a repository where a push to the default branch ran a check that no pull request names,
     `git.check_runs` with that branch returns the pushed commit's id as `commit` and lists the
     check run with its id, and `git.check_log` with that id returns its log. The same call with the
     commit id, in upper case, returns the same runs with `commit` in lower case and `branch` null.
231. A completed, a failing and a queued run return with their platform values, the queued one with
     a null `conclusion` and counted as `queued`. The conclusion filter returns the rows A31.3
     states, with the unfiltered `counts` and `total`.
232. A commit with no check runs returns `runs` empty, `total` 0 and `truncated` false. A commit the
     platform answers with a 422 refuses `remote_refused` with that status, never an empty list.
233. 250 runs are read in three pages and all returned, and 620 return 500 with `truncated` true.
234. Both `commit` and `branch`, neither, a 39-character and a non-hexadecimal commit, null for each
     argument, a branch the validator refuses, an invalid filter and an unknown argument each refuse
     `invalid_params` with no platform request and no credential read.
235. A branch reply naming another ref, naming an object of type `tag`, or holding a malformed id
     refuses `remote_response`, and the same call answers once the reply is right (control). A
     branch the platform does not hold is its refusal. A branch name holding `/` is requested with
     its separators as they are.
236. A repository outside the allowlist refuses before the policy check, a denied policy row
     refuses with no platform request, a local mapping refuses `remote_scheme` with no credential
     read, and a repository answering under another name refuses `repository_identity_mismatch`
     after one request. Every request is a `GET`, no receipt is written, the classifier lists the
     verb as a read, and every published verb total counts it.

Mutation expectations, stated before running: resolving the branch through the prefix-matching
reference listing turns 235 red; answering an empty list for the platform's 422 turns 232 red;
filtering before counting turns 231 red; accepting both selectors turns 234 red.

## Amendment 44 (2026-12-12) — a pull request conversation comment

**Status**: Accepted 2026-12-13 (#7921), for #7897. The ADR's Accepted status and earlier amendments stand.

A caller that closes a pull request may need to say where the change landed. A conversation
comment can leave that disposition beside the close. Amendment 37 keeps `git.issue_comment`
exclusive to issues. A pull request number there still refuses `target_is_pull_request`.

### A44.1 Target and admission

`git.pr_comment(repo, number, body, expected_head?, session_id?)` adds one conversation comment to
an open, closed or merged pull request. It grants no edit, review, approval, merge or close
authority. It changes no branch. There is no inline review target. A computer may serve this write
where it serves the repository writes of Amendment 37, under the same credential, allowance and
receipt requirements. Enabling another write grants no access to this one.

1. Admit only these keys. Apply Amendment 37's positive number normalization and nonempty,
   NUL-free string body, the common session rule and the 1 MiB serialized mutation-input bound.
   A supplied `expected_head` is a full 40-digit hexadecimal commit id, compared in lowercase as
   in Amendment 17. A null, short or malformed head refuses `invalid_params`. Reject invalid
   arguments before any network request.
2. Require the repository write grant and this verb's own `git.pr_comment` policy. Apply
   Amendment 17 item 3's admission order, HTTPS mapping, dispatching actor's credential, verified
   account, repository identity and visibility, and Amendment 37's repository write allowance.
   No branch pattern is needed. Only the configured repository is addressed.
3. Read `GET /repos/{owner}/{repo}/pulls/{number}` afresh on every call. Require that number,
   the verified base repository, author login, head id and a valid pull request state. Apply
   the existing pull request read refusals. A plain issue, missing pull request or malformed
   reply cannot authorize a comment. A supplied head that differs refuses
   `expected_head_mismatch` before publication intent. The head is observed even when the
   caller omits the check.
4. Require opener authority under Amendment 17 item 4. The verified platform login matches
   the author, or a corresponding successful `git.pr_open` receipt for this repository and
   number belongs to the actor or its credential reference. Everyone else needs an explicit
   allow from `git.pr_comment.others` in addition to the ordinary checks. Missing, unavailable
   or denying alternate authority refuses `not_opener`. Record the authority source and any
   policy decision as for `git.pr_edit`.
5. Apply Amendment 41 to this verb's `body`, including its visibility rule, product wording,
   text-free attempt, `public_text_refused` evidence and redaction. Persist the admitted
   publication intent, target, observed head and authority before sending. A failed intent
   write sends nothing.

### A44.2 Publication and evidence

Send exactly one `POST /repos/{owner}/{repo}/issues/{number}/comments` with only `body`.
The [conversation endpoint](https://docs.github.com/en/rest/issues/comments#create-an-issue-comment)
takes no head condition. The check above binds the preceding read only. A head change between
the read and the POST can leave a comment on a newer revision. The receipt and help describe
`head_sha` as the head observed before publication. Never claim an atomic head check.

Accept a 201 reply only with a positive comment id, the verified account as author, the exact
body bytes and both target URLs. For configured slug `S`, number `N` and comment id `I`,
`issue_url` must equal `https://api.github.com/repos/S/issues/N` and `html_url` must equal
`https://github.com/S/pull/N#issuecomment-I`. Return
`{repo, slug, number, head_sha, comment_id, url, authority, receipt_id}` with the verified HTML
URL. The successful receipt carries the same evidence. Preserve the existing response bound,
rate-limit reporting, redaction and definite platform rejection handling. A lost response or an
unverifiable success after send leaves an unknown outcome. Never retry automatically or infer
success by searching for the same text.

### Acceptance

237. The opener comments on an open, closed and merged pull request. Cover platform login,
     actor receipt and credential-reference receipt. A non-opener succeeds only with the
     separate allow. Missing, denying and unavailable alternate policy send no POST. An issue
     comment grant alone also sends none.
238. A plain issue, wrong repository or number, malformed head, stale head, missing credential,
     denied grant, spent allowance or local mapping sends no POST. The issue verb keeps its
     prior refusal. With no head supplied the fresh read still runs. Move the head after that
     read and verify the one POST carries only the body and the receipt keeps the observed head.
239. Cover the input boundary, unknown arguments, an empty or NUL-containing body, visibility
     and Amendment 41's text refusal on a computer. Inspect the attempt, reply, audit and logs
     for refused text. A failed durable intent prevents the write.
240. Verify the success fields and mutate each target URL, author, id and body independently.
     Each unverifiable success and a dropped reply after publication leave one POST and an
     unknown outcome. Exercise a definite rejection separately. The classifier and published
     catalogs count one additional write.

Mutation expectations before execution — accepting issue URLs as browser URLs breaks 240,
sharing the issue comment permission breaks 237, skipping the read on an omitted head breaks
238, and retaining the body in the initial receipt breaks 239.

## Amendment 45 (2026-12-13) — request a rerun or cancellation for a pull request

**Status**: Accepted 2026-12-13 (#7932), for #7892. The ADR's Accepted status and earlier amendments stand.

`git.check_rerun(repo, number, check_run, expected_head, session_id?)` requests another
attempt of the entire workflow run that owns a check. `git.check_cancel` takes the same
arguments and requests ordinary cancellation of that run. One check identifies the run.
All its jobs can be affected. Neither verb changes a ref, enables debug logging, forces
cancellation or targets an individual job.

### A45.1 Admission

1. Use closed arguments, the existing positive number normalization for `number` and
   `check_run`, a required 40-hex commit id in either case compared in lowercase, and the
   common optional session rule. Invalid arguments refuse `invalid_params` before any
   credential or platform access.
2. Apply Amendment 42 item 3 in order. Require a repository write row, this verb's own
   policy, the HTTPS mapping, the dispatching actor's credential, verified account,
   repository identity and visibility. Charge the shared remote allowance. A computer may
   serve these writes under the same requirements. Neither write implies the other. Both
   are classified as writes, unavailable during degraded admission.
3. Read the numbered pull request afresh. Require it open and unmerged in the verified
   repository, its head in that same repository and at `expected_head`. Use Amendment 42's
   refusals and opener test. For these two writes, opener authority by receipt requires a
   committed `git.pr_open` receipt whose URL exactly matches this pull request in the
   currently verified repository. Anyone else needs an explicit allow from this verb's own
   `.others` policy. Carry the authority source and decision as there.

### A45.2 Bind the check to one current attempt

Use GET under the configured repository `S` for every read. Assemble paths locally.
A response URL is data to compare. Never follow it or select a run by a display name.

1. Read `check-runs/{check_run}`. Require that id, the `github-actions` app, a positive
   check suite id, the expected head SHA and a single association to this pull request.
   Parse only `https://github.com/S/actions/runs/R/job/J` as the details URL, with canonical
   positive decimal ids. The check id and job id need not coincide.
2. Read `actions/jobs/J`. Require id J, run id R, a positive attempt A and the expected
   head SHA. Verify its HTML URL against the details URL and its run and check links
   against the exact API URLs for R and the original check (Amendment 38).
3. Read `actions/runs/R` for the current attempt. Require id R, a positive workflow id,
   the same suite, attempt A, event `pull_request`, the verified repository for both base
   and head, the pull request's exact head branch, and the expected head SHA. Require one
   associated pull request. Both associations must name this number, branch and head SHA.
   A pull request link can follow a newer head. Verify the three objects' own SHAs
   independently. A suite can span attempts.
4. Rerun requires the workflow run to be `completed`. Cancel requires `queued` or
   `in_progress`. Use the run's status even if the selected job has finished. Immediately
   before recording intent re-read the pull request and repeat the checks in A45.1 item 3, requiring
   the same branch. Refuse a changed head, fork or closure as above.

A different app, association, event, repository, branch, SHA, suite or attempt refuses
`check_run_mismatch`. An ineligible run state refuses `workflow_state`. Malformed replies,
ids or links refuse `remote_response`. All refuse before the POST. Preserve the existing
size, redaction, rate-limit and remote refusal rules.

### A45.3 One request and one observation

Persist one intent recording verb, repository, actor, authority, number, observed head and
branch, check, suite, job, workflow, run, attempt and prior state. If intent fails, send
nothing. Under `/repos/S/actions/runs/R` issue exactly one bodyless POST. GitHub documents
[rerun](https://docs.github.com/en/rest/actions/workflow-runs#re-run-a-workflow) at
`/rerun` with 201 and [cancel](https://docs.github.com/en/rest/actions/workflow-runs#cancel-a-workflow-run)
at `/cancel` with 202. Both need `actions:write`. Name the required permission on a write
authorization refusal without guessing what credentials the caller holds. Neither endpoint
takes a head or attempt condition. Concurrent changes remain possible after the reads.
Never claim an atomic comparison or retry a write.

After the expected response, GET the same run once. Verify its identity, workflow,
repository, event, association, branch and head as above. Require the same attempt for
cancel. For rerun require A or exactly A+1. Check the addition for overflow. Return and record
`{repo, slug, number, head_sha, authority, check_run, job_id, workflow_id, run_id,
prior_attempt, run_attempt, status, conclusion, accepted, receipt_id}`. The committed operation is the
accepted request (`accepted: true`). Report the observed attempt, status and nullable
conclusion literally. An unchanged status is possible. A 202 never proves that execution
stopped. A 201 never proves that any new job ran.

A definite rejection including cancel's 409 gives Amendment 30's `remote_refused` and
`not_committed`. A lost reply, unexpected success status or failed or inconsistent
observation after send leaves `unknown` with the receipt id. Preserve any observed
acknowledgment and do not describe a failed follow-up as a rejected write.
`git.reconcile` leaves an unknown receipt unchanged without credentials or traffic.
A later state cannot identify who caused it.

### Acceptance

241. Exercise each opener path, each independent policy and alternate authority, malformed
     arguments, absent write admission, a closed pull request, fork, wrong and moving head.
     Check admission order, catalogs and both write classifications. Where a computer serves
     either write, parity with this path is checked in that computer's own suite, outside this
     repository.
242. Use unequal job and check ids. Mutate each id, link, app, suite, repository, branch,
     event, association and SHA separately. Include a current linked pull request on an old
     SHA and an earlier job in the same suite. No rejected case sends a POST.
243. Rerun a completed run. Cancel queued and running runs including a completed job in a
     running workflow. Invert each state check. Fail the intent. Count exactly one durable
     intent before each admitted POST, one POST and one subsequent read on acknowledgment.
244. Cover unchanged and advanced observations, a skipped or changed attempt, 409, denial,
     unexpected 2xx, lost reply and failed read. Verify disposition, redaction, receipt
     evidence and inert reconciliation. No test touches a live workflow.

Mutation expectations before execution — equating job and check ids or ignoring the attempt
breaks 242. Using job status breaks 243. Reporting an immediate cancellation or retrying after
a lost response breaks 244.
