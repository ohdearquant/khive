# `git.check_log`

`git.check_log(repo, check_run, tail_lines?)` reads a completed GitHub Actions check run's
log, stores its cleaned bytes in the blob store, and returns the content reference under `log`.
The source, access checks, download limits and cleaning follow ADR-182 Amendment 18;
Amendment 31 adds the requested inline line count.

`tail_lines` is an integer from 0 through 200, defaulting to 200. Null, fractions, strings,
negative values and values above 200 are refused before policy, credential or platform access.
A positive value returns that many final lines at most under `tail`, still capped at 16 KiB
on a UTF-8 character boundary. A final newline does not add an empty line.

Zero omits `tail`; `log`, check-run metadata and the byte/completeness fields remain. It still
reads and stores the log. The log's byte cap (`KHIVE_GIT_CHECK_LOG_MAX_BYTES`, 8 MiB by default)
and the 16 KiB inline cap are unchanged by `tail_lines`.

[Platform refusals](platform-refusals.md), including log redirects and downloads,
include the HTTP status and available cleaned message. They write no operation receipt.
