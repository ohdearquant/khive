# `git.job_log`

`git.job_log(repo, job_id, tail_lines?, grep?)` retrieves a completed GitHub Actions
job's log and stores the cleaned, redacted text in the blob store. ADR-182 Amendment 38
and the [shared Actions read rules](runs.md#shared-actions-read-rules) apply. Use the
positive job id from [`git.run_jobs`](run_jobs.md). For a check run id use
[`git.check_log`](check_log.md). Both operations require domain `Write` access because
they publish a blob. The repository token needs only read access.

The job must be completed or the call refuses `check_not_completed`. Before downloading,
the call checks the job, its run and the linked GitHub Actions check in the verified
repository, including their commit ids and the check's link back to the job. A mismatch
refuses `remote_response`. The blob store must be available.

The reply includes `job_id`, `run_id`, `check_run_id` and the stored blob reference
`log`. `total_bytes` counts original bytes, `kept_bytes` counts retained bytes before
cleaning, and `bytes` counts stored bytes. `complete` means all original bytes were
retained. `KHIVE_GIT_CHECK_LOG_MAX_BYTES` bounds the retained suffix, defaulting to
8 MiB and clamped to 1 byte through 64 MiB.

`grep` is a case-sensitive literal substring of 1 to 256 UTF-8 bytes without NUL.
The reply echoes it or returns null when it was omitted. `matched_lines` counts all
matching lines in the cleaned retained text, or all its lines without a filter.
`match_scope` is `"kept_log"`. No count covers discarded bytes. Neither filter nor
tail length changes the stored log.

`tail_lines` takes 0 through 200 and defaults to 200. With a positive value, `tail`
contains the last matching lines in their original order, capped at 16 KiB on a UTF-8
boundary. No match returns an empty string. Zero omits `tail` and still returns the
blob reference and counts.
