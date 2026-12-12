# `git.pr_state`

`git.pr_state(repo, number, conclusions?)` reads a pull request and the check runs at its head.
ADR-182 Amendment 15 defines the read; Amendment 31 adds the optional run filter.

`conclusions` is an optional nonempty array of the REST check-run conclusions:
`action_required`, `cancelled`, `failure`, `neutral`, `success`, `skipped`, `stale`, `timed_out`.
These are the [GitHub REST check-run vocabulary](https://docs.github.com/en/rest/checks/runs).
Unknown names, status names such as `in_progress`, null, empty arrays, non-arrays and non-string members are
refused before policy, credentials or platform access. Names are exact and case sensitive.

Omission returns all fetched runs, including pending runs whose conclusion is null. A list
returns only matching rows under `checks.runs`; an empty list refuses `invalid_params`. Duplicate names
are harmless and are echoed as supplied. `checks.conclusions` names the requested filter and
is null when the argument was omitted.

The filter applies after reading and counting. `checks.counts` includes every fetched run,
including uncompleted runs counted by status; `checks.total` remains the platform's total,
and `checks.truncated` still reports whether the read cap omitted rows. Filtering out rows
does not make the read truncated. The existing cap of 500 fetched runs remains, so counts
cover those fetched rows when the platform has more. Statuses and reviews are unchanged.

[Platform refusals](platform-refusals.md) include the HTTP status and available
cleaned message, without writing an operation receipt.
