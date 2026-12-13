# Requesting a workflow rerun or cancellation

Both verbs act on the **entire workflow run** associated with a pull request check.
A rerun includes all jobs. Cancellation requests an ordinary stop. Neither verb targets
an individual job, forces cancellation, enables debug logging or changes a branch.

```text
git.check_rerun(repo, number, check_run, expected_head, session_id?)
git.check_cancel(repo, number, check_run, expected_head, session_id?)
```

Use a positive pull request number, a positive check run id and the full 40-hex head SHA.
The job and check can have different ids. A repository write grant and the requested
verb's own policy are required. The server verifies the HTTPS repository and the caller's
account. Platform authorization requires `actions:write`. A caller without opener
authority needs the corresponding `git.check_rerun.others` or `git.check_cancel.others`
allow. These policies are independent. A receipt grants opener authority only for a committed
`git.pr_open` with the exact pull request URL in the currently verified repository.

The server reads the open pull request, the check, its linked job and the current workflow
run. The head branch must belong to the same repository. Check and run must identify only
this pull request. The job must belong to the current attempt. The server checks the
three commit ids independently because a pull request link can move ahead of a check.
It compares response URLs with expected links and never follows them.

| Request            | Required workflow status  | Platform acknowledgment |
| ------------------ | ------------------------- | ----------------------- |
| `git.check_rerun`  | `completed`               | 201                     |
| `git.check_cancel` | `queued` or `in_progress` | 202                     |

Immediately before saving the intent the server checks the pull request again.
The single POST has no head or attempt condition. A concurrent change remains possible.
After an acknowledgment the server reads the run once. Success records `accepted`,
`repo`, `slug`, `number`, `head_sha`, `authority`, `check_run`, `job_id`, `workflow_id`,
`run_id`, `prior_attempt`, `run_attempt`, `status`, `conclusion` and `receipt_id`.

`accepted: true` confirms the request. The observation may show an unchanged run or
a null conclusion. A job can still be running after cancellation. A rerun can show
the same attempt or the immediately following one.

A definite refusal, including a 409 on cancel, leaves the operation `not_committed`.
An unexpected success status, a lost reply or an unverifiable observation leaves the
operation `unknown`. The receipt preserves an acknowledgment when available.
The server never retries automatically. `git.reconcile` preserves this uncertainty
without platform traffic.
