# `git.run_jobs`

`git.run_jobs(repo, run_id)` reads the jobs of one GitHub Actions run under ADR-182
Amendment 38. Give a positive run id from [`git.runs`](runs.md). The
[shared Actions read rules](runs.md#shared-actions-read-rules) apply.

The call reads the run once and lists jobs for the observed `run_attempt`. A rerun
during paging cannot switch the listing to a later attempt. It reads up to ten pages
of 100 jobs, stopping on a short page or when it reaches the first page's `total`.
The reply adds `run_id`, `run_attempt`, `jobs`, `total` and `truncated`. A true
`truncated` means fewer jobs were returned than the reported total.

Each job has `id`, `name`, `status`, `conclusion`, `created_at`, `started_at`,
`completed_at`, `queue_seconds`, `run_seconds` and `steps`. Each step has `number`,
`name`, `status`, `conclusion`, `started_at` and `completed_at`. All steps are returned
in platform order. Conclusions and times may be null. Use a completed job's `id`
with [`git.job_log`](job_log.md).

Times use RFC 3339. Queue time runs from job creation to start, and execution time from
start to completion. Both keep fractional seconds. A missing endpoint makes the
corresponding duration null. When the platform omits job creation time, both
`created_at` and `queue_seconds` are null. Workflow creation time cannot fill that gap.

A changing or overrun total, a page over 100 jobs, a repeated job id, an inconsistent
run or attempt, a malformed run or check link, a nonpositive or repeated step number,
or a malformed or reversed time pair refuses `remote_response`.
