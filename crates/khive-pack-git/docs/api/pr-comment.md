# Commenting on a pull request

`git.pr_comment(repo, number, body, expected_head?, session_id?)` adds a conversation
comment to an open, closed or merged pull request. Use a positive pull request number
and a nonempty body without NUL. The entire serialized input must fit in 1 MiB.

```text
git.pr_comment(repo="/work/acme", number=42, body="The fix landed in #57.")
```

The caller needs a repository write grant and an allow from `git.pr_comment`.
The grant needs no branch pattern. The server checks the configured HTTPS mapping,
account, repository and visibility. It reads the pull request on every call.
The verified account must match the author, or the actor or credential reference
must have a successful open receipt for this repository and number. Other callers
need a separate `git.pr_comment.others` allow. An issue comment grant alone gives
no access. `git.issue_comment` continues to reject pull requests.

An optional `expected_head` must be a full 40-digit hexadecimal commit id.
A stale head refuses `expected_head_mismatch`. The response's `head_sha` is the
head observed before publication. GitHub takes no head condition on a conversation
comment, so the comment can land after the head moves.

For a verified public repository the server checks the body against the configured
public write rules before storing intent. A `public_text_refused` reply names the
rule and field. Neither the initial attempt nor the refusal retains the body.
A failed intent write prevents publication.

Success returns `repo`, `slug`, `number`, `head_sha`, `comment_id`, `url`, `authority`
and `receipt_id`. The server checks the response status, author, exact body, positive
comment id and both target URLs. A lost or unverifiable response leaves the outcome
`unknown`. There is no automatic retry. `git.reconcile` preserves the uncertainty.
Check the conversation before deciding whether to post again.
