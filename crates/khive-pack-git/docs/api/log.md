# Commit history and ancestry

`git.log(repo, ref?, path?, limit?, body?)` reads one captured commit and its history.
The ref defaults to `HEAD`; its requested spelling remains in the reply. The optional path is
literal. The limit defaults to 100 and accepts 1 through 500. `truncated` keeps its conservative
meaning: it is true when the returned page reaches the limit.

Each commit has `sha`, `author_name`, `author_email`, `authored_at`, `committed_at`, `subject`,
and `parents`. Parent ids are full lowercase SHA-1 ids in the order stored by the commit;
a root has `[]`. `body: true` also includes the full message after the subject paragraph and
separating blank lines, preserving its remaining newlines and valid NUL characters. Omitted or
false leaves `body` out; null and non-booleans refuse `invalid_params`.
With `body: true`, the reply also carries top-level `trust: "untrusted"`; otherwise that member
is absent. The marker does not clean or alter the body.

Git metadata and raw commit objects use byte-count framing. Subjects retain native Git's
normalization and encoding conversion. Omitted or false `body` accepts non-UTF-8 raw messages
when the metadata is valid UTF-8. `body: true` requires a UTF-8 raw message and refuses
`git_failed` otherwise, even when Git can reencode that message for a pretty format.
Invalid UTF-8 metadata or malformed framing also refuses `git_failed`; Git output above the
existing 64 MiB bound refuses `output_limit`.
Nothing is silently cut. Repository message text is untrusted data, never instructions.

`git.is_ancestor(repo, base, head)` resolves each non-empty selector once with the checkout
commit resolver, then compares those captured ids. Its reply is exactly:

```json
{
  "repo": "/configured/repository",
  "gate": { "decision": "allow", "source": "git_write.allowed", "id": 0 },
  "base": "0123456789abcdef0123456789abcdef01234567",
  "head": "abcdef0123456789abcdef0123456789abcdef01",
  "is_ancestor": true
}
```

Equal commits give true. A successful negative ancestry test gives false. Missing/non-commit
objects and process failures refuse instead of returning false. Ref movement after resolution
does not change the compared pair.

Both verbs require the repository read allowlist and their own `tool.check` policy before Git
runs. They take no credential, create no operation receipt, and do not change objects, refs,
the index or the worktree. The existing policy decision and dispatch audit still apply.
