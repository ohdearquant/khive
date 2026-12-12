# `git.commit`: paths-form readback

The paths form stages the requested paths and commits them, or commits the
tracked changes when `paths` is absent. Its existing policy checks, author
selection, repository locking and write scope apply before the mutation.

An ordinary verified success remains `{repo, sha, git_tree}`. `sha` identifies
the commit and `git_tree` identifies its root Git tree.

If the Git commit process succeeds but a later metadata read fails, the call
still succeeds and adds `disposition: "committed"` and an `unavailable` object.
Each unavailable field is omitted from the result and has a stable reason:

| Failed read                                            | Returned metadata | `unavailable`                                            |
| ------------------------------------------------------ | ----------------- | -------------------------------------------------------- |
| `rev-parse HEAD` (including empty or malformed output) | `repo`, `branch`  | `{sha: "head_read_failed", git_tree: "sha_unavailable"}` |
| The known commit's root tree                           | `repo`, `sha`     | `{git_tree: "tree_read_failed"}`                         |

When the SHA is unavailable, `branch` names the target selected during preflight;
it is not a permanent commit identifier.

The successful commit process establishes that the write happened. The handler
does not infer a SHA from command output, manufacture an unread field, or repeat
the commit. **Do not retry this successful mutation.** Inspect the repository
separately if the missing metadata is needed. The supplementary Git audit records
success and retains the same known fields, disposition and unavailable reasons.

A failure before the commit process reports success keeps its existing error
behavior. The tree-manifest form and its durable receipt contract are unchanged.
