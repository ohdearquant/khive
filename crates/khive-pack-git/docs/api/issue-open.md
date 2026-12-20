# Opening an issue

`git.issue_open(repo, title, body, session_id?)` opens one issue in the configured
HTTPS repository. A title must be nonempty, without surrounding whitespace or
control characters. The body may be empty. Neither may contain NUL; the entire
serialized input must fit the existing 1 MiB mutation bound. No label, assignee,
milestone, branch, remote or program override is accepted.

The caller gate, repository write allowlist and `git.issue_open` tool policy must
allow the call. No branch pattern needs to match. The pack resolves only the
actor's credential, proves its account, and verifies repository identity and
visibility. A local mapping refuses `remote_scheme` before credential access.

A durable intent precedes one POST. Success returns `repo`, `slug`, `number`,
`url`, `state: "open"` and `receipt_id`. The response must show the exact sent
title and body, a positive number, its repository-bound issue URL, the open state,
the verified author and no pull request marker. The receipt keeps that identity.
[Public write rules](public-writes.md) apply before storing the title and body.

A definite platform rejection is `not_committed`. A lost, timed-out or invalid
post-send response is `unknown`, with no automatic retry. `git.reconcile` leaves
it unknown without credential or platform access: a matching title cannot prove
which call created an issue. Existing redaction, bounded platform responses and
rate-limit reporting apply. See ADR-182 Amendment 36 and issue #7060.

A [platform refusal](platform-refusals.md) keeps its HTTP status and available
cleaned message in the reply and the receipt's `remote_refusal` result field.
