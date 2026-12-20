# Commenting on an issue

[Public write rules](public-writes.md) apply before storing the comment body.

`git.issue_comment(repo, number, body, session_id?)` posts one comment on an
issue in the configured HTTPS repository. `number` is positive. `body` is
nonempty and may not contain NUL; the entire serialized input must fit the
existing 1 MiB mutation bound. No other argument is accepted.

The caller gate, repository write allowlist and `git.issue_comment` tool policy
must allow the call. No branch pattern needs to match, and the caller need not
have opened the issue. The pack resolves only the actor's credential, proves its
account, and verifies repository identity and visibility. A local mapping
refuses `remote_scheme` before credential access.

The target is read first and has to be an issue: a pull request's number refuses
`target_is_pull_request` before any write. A durable intent then precedes one
POST. Success returns `repo`, `slug`, `number`, `comment_id`, `url` and
`receipt_id`. The response must show a positive comment id, a URL in the
configured repository and that issue, the verified author and a body equal byte
for byte to the one sent.

A definite platform rejection is `not_committed`. A lost, timed-out or invalid
post-send response is `unknown`, with no automatic retry. `git.reconcile` leaves
it unknown: a similar comment cannot prove which call wrote it. Existing
redaction, bounded platform responses and rate-limit reporting apply. See
ADR-182 Amendment 37 and issue #7002.

A [platform refusal](platform-refusals.md) keeps its HTTP status and available
cleaned message in the reply and the receipt's `remote_refusal` result field.
