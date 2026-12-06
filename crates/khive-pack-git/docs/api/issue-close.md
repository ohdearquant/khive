# Closing an issue

`git.issue_close(repo, number, session_id?)` closes one open issue in the
configured HTTPS repository as completed. `number` is positive. No reason, body
or other argument is accepted.

The caller gate, repository write allowlist and `git.issue_close` tool policy
must allow the call. No branch pattern needs to match. The pack resolves only the
actor's credential, proves its account, and verifies repository identity and
visibility. A local mapping refuses `remote_scheme` before credential access.

The target is read first and has to be an issue: a pull request's number refuses
`target_is_pull_request`, and an issue already closed refuses `issue_closed`,
each before any write. The caller must have opened the issue: the platform names
its account as the author, or this actor holds a successful `git.issue_open`
receipt for the same repository and number. Anyone else needs the
`git.issue_close.others` policy row, and without it the call refuses
`not_opener`.

A durable intent precedes one PATCH that sends `state: "closed"` and
`state_reason: "completed"`. Success returns `repo`, `slug`, `number`,
`state: "closed"`, `state_reason: "completed"`, `authority` and `receipt_id`.
`authority` is one of `{source: "platform_login"}`,
`{source: "issue_open_receipt"}` and `{source: "policy", policy}`. The response
must show the same number, the closed state, the completed reason and no pull
request marker. The close is not conditional on the state read before it.

A definite platform rejection is `not_committed`. A lost, timed-out or invalid
post-send response is `unknown`, with no automatic retry. `git.reconcile` leaves
it unknown: a later closed state cannot prove which call closed the issue.
Existing redaction, bounded platform responses and rate-limit reporting apply.
See ADR-182 Amendment 37 and issue #7002.

A [platform refusal](platform-refusals.md) keeps its HTTP status and available
cleaned message in the reply and the receipt's `remote_refusal` result field.
