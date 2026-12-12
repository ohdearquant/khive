# `git.check_runs`

`git.check_runs(repo, commit?, branch?, conclusions?)` reads the check runs at one commit.
ADR-182 Amendment 43 defines the read. It covers runs that no pull request names, such as a
job that runs only on a push to a branch, and returns each run's id, which `git.check_log`
takes unchanged.

Exactly one of `commit` and `branch` is given. `commit` is a full 40-character hexadecimal id
in either case; it is read as given and returned in lower case. `branch` is a branch name the
branch name validator accepts. Its head is read once from the branch reference, which must name
`refs/heads/<branch>` and an object of type `commit`; a branch that moves after that read is not
followed. A missing branch is a [platform refusal](platform-refusals.md). Both, neither, null, a
short or non-hexadecimal commit and an invalid branch name are refused `invalid_params` before
policy, credentials or platform access.

`conclusions` is the optional filter `git.pr_state` takes, with the same vocabulary, refusals
and counting: the filter applies after reading and counting, `checks.counts` covers every
fetched run, `checks.total` is the platform's total, and the read stops at 500 fetched runs
with `checks.truncated` set when the platform has more.

The reply carries `repo`, `gate`, `slug`, `commit` (the commit the runs were read at),
`branch` (null for a commit read), `checks` in the shape `git.pr_state` returns, and
`text_altered`. A commit the platform does not know is a platform refusal with its status and
message; a known commit with no runs returns `checks.total` 0.

The call is a repository read under the read allowlist and policy. It writes no operation
receipt and changes nothing on the platform.
