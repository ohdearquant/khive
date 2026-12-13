# Screening text on public repository writes

The host administrator can set `public_write_rules` in the trusted startup configuration.
An absent or empty list leaves screening off. Check the effective rule count at startup.
Rules cannot be supplied by callers or selected from repository contents.

```toml
[git_write]
public_write_rules = [
    { id = "unfinished", fields = ["title", "body"], contains = "DRAFT ONLY", ascii_case_insensitive = true }
]
```

After admission the server verifies the platform repository, visibility and target,
including any head or opener check. Only a verified public repository uses these rules.
Private and internal repositories retain the exact text supplied.

| Verb                                  | Text checked                    |
| ------------------------------------- | ------------------------------- |
| `git.issue_open`, `git.pr_open`       | Title and body                  |
| `git.pr_edit`                         | Supplied title or body, or both |
| `git.issue_comment`, `git.pr_comment` | Body                            |

The server checks the title before the body and applies rules in list order.
A rule matches a literal substring. Matching is case-sensitive unless
`ascii_case_insensitive` is true, which folds ASCII letters only.
A match refuses the call with `public_text_refused`. The reply and receipt name the
first matching `rule_id` and `field`. They omit submitted text and matched literals.

The first receipt contains no supplied title or body. After all checks pass the server
records publication intent before sending one request. A failure to store intent prevents
publication. A lost response may leave an unknown outcome. Check the target before
deciding whether to try again.

See [ADR-182 Amendment 41](../../../../docs/adr/ADR-182-git-dev-loop-verbs.md#amendment-41-2026-12-06-screening-text-before-a-public-repository-write)
for rule limits and validation.
