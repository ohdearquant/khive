# `git.runs`

`git.runs(repo, workflow?, branch?, event?, status?, limit?)` lists the first page of
GitHub Actions runs in platform order. Use a returned run's `id` with
[`git.run_jobs`](run_jobs.md) to inspect its jobs. ADR-182 Amendment 38 defines these reads.

- Omit `workflow` for all workflows or give a positive workflow id.
- `branch` and `event` are literal filters of 1 to 256 UTF-8 bytes without NUL.
- `status` takes `completed`, `action_required`, `cancelled`, `failure`, `neutral`, `skipped`,
  `stale`, `success`, `timed_out`, `in_progress`, `queued`, `requested`, `waiting` or `pending`.
- `limit` is 1 through 100 and defaults to 20. There is no cursor to older pages.

The reply echoes `workflow`, `branch`, `event`, `status` and the effective `limit` in
`filters`. An omitted filter is null. `total` is the platform count. `truncated` is true
when `runs` has fewer rows than `total`. Each row has `id`, `workflow_id`, `name`, `event`,
`head_sha`, `head_branch`, `status`, `conclusion`, `created_at`, `updated_at` and
`run_attempt`. The branch and conclusion may be null. Times use RFC 3339. A malformed row
or a list longer than either the requested limit or the reported total refuses
`remote_response`.

## Shared Actions read rules

All three calls require the repository read allowlist, their own policy check, the HTTPS
mapping, the actor's credential, verified repository identity and visibility, and the shared
request allowance. Only the named arguments are admitted. Numeric arguments must be whole
numbers. Null arguments and invalid bounds refuse `invalid_params` before a request.

Replies include `repo`, `gate`, `slug`, the boolean `text_altered` and `trust` set to
`"untrusted"`. Treat even cleaned names and logs as untrusted text. An API response is
bounded at 8 MiB. [Platform refusals](platform-refusals.md) keep their status and rate-limit
evidence. For a 401, 403 or 404 refusal from an Actions endpoint, `required_permission`
names `actions:read` as the endpoint requirement. The cause of the refusal may differ.
There is no automatic retry, operation receipt, ref change or platform mutation.
[`git.job_log`](job_log.md) also stores a local copy of the cleaned log.
