# Bringing a pull request up to date with its base

`git.pr_update_branch(repo, number, expected_head, session_id?)` asks the
platform to merge the base branch into an open pull request's head branch.
`number` is positive and `expected_head` is a full 40-hex commit id. No other
argument is accepted: the verb asks for no rebase and names no merge method.

The caller gate, repository write allowlist and `git.pr_update_branch` tool
policy must allow the call. No branch pattern needs to match: the head branch
belongs to the pull request, not to the caller's push allowlist. The pack
resolves only the actor's credential, proves its account, and verifies
repository identity and visibility. A local mapping refuses `remote_scheme`
before credential access.

The pull request is read first. A closed or merged pull request refuses
`pull_request_closed`, a head other than `expected_head` refuses
`expected_head_mismatch`, and a head branch in another repository refuses
`head_in_fork`, each before any write. The caller must have opened the pull
request: the platform names its account as the author, or this actor holds a
`git.pr_open` receipt for the same repository and number. Anyone else needs the
`git.pr_update_branch.others` policy row, and without it the call refuses
`not_opener`.

A durable intent precedes one `PUT` to the pull request's `update-branch`
endpoint whose body is `expected_head_sha: <expected_head>` and nothing else.
The platform answers `202` when it accepts the request, before the merge is
applied, and the reply names no commit. So a `202` leaves the receipt `unknown`,
and the pack reads the pull request again at 1, 2, 4, 8 and 15 seconds after
the reply, stopping at the first read whose head is not `expected_head`. Any
other success status leaves the receipt `unknown` with `remote_response`.

On the first read that shows a new head, the pack reads that commit. The
receipt is committed only when the commit has exactly two parents, the first
`expected_head` and the second the base commit that same read reports. Success
returns `repo`, `slug`, `number`, `previous_head`, `head_sha`, `base_sha`,
`authority` and `receipt_id`. `authority` is one of
`{source: "platform_login"}`, `{source: "pr_open_receipt"}` and
`{source: "policy", policy}`.

Anything else stays `unknown`:

- `parents_mismatch` when the new head has one parent, three, a parent other
  than those two, or its commit read fails. The receipt names the new head, the
  base commit and the parents read. A head moved by someone else's push between
  the request and the read ends here, not as a success.
- `head_not_moved` when none of the five reads shows a moved head, with the head
  last read. A conflict the platform accepts with a `202` and never applies ends
  here.
- A lost, timed-out or invalid reply after the request was sent.

Each platform call is abandoned after 60 seconds. A read still running when its
slot passes delays the later reads and skips none of them, so the call holds a
request at most 421 seconds after it sends the update: 60 for the update
request, reads until 301 seconds after the reply when every read takes its whole
limit, and 60 for the commit read. Through the daemon, a caller that stops
waiting first, at its request read timeout (`KHIVE_REQUEST_READ_TIMEOUT_SECS`,
30 seconds by default), is answered `daemon_slow` with an `unknown` disposition
and nothing is retried; the daemon does not cut the call, and `git.receipts`
shows how the receipt ended. A call cut after the update was sent, as by a
process exit, leaves the receipt it persisted before sending: `unknown`, with no
reason, no finish time and `previous_head` named.

A definite platform rejection, such as a `422` for a conflict or a moved head,
or a `403`, is `not_committed`. Nothing retries and no second request is sent.
`git.reconcile` leaves an unknown receipt unknown: a head that moves later can be
anyone's push or update, so a later read cannot show that this receipt caused
it. Existing redaction, bounded platform responses and rate-limit reporting
apply. See ADR-182 Amendment 42.

A [platform refusal](platform-refusals.md) keeps its HTTP status and available
cleaned message in the reply and the receipt's `remote_refusal` result field.
