# Platform refusals

A platform API refusal keeps the existing `remote_refused` reason and adds its
HTTP status and available message. For example, a read can return
`remote_refused: status 404: Not Found`. A write includes its receipt identifier.
For `git.pr_open`, the refused create request also names its dispatcher step:

```text
remote_refused; receipt_id=<id>: step=create; status 422: Validation Failed: A pull request already exists for owner:branch.
```

The message combines the platform's top-level JSON `message` and its `errors`
entries. The transport normalizes whitespace, removes hidden characters and
redacts the call's credential, platform-shaped tokens and URL userinfo before
retaining at most 1,000 Unicode scalar values. A longer message ends with
`[cut at 1000 characters]` in the reply. When no usable message exists, only
`status <N>` is retained after any dispatcher step. Response headers and other body fields are omitted.

A confirmed platform API refusal reports `domain_disposition: not_committed`.
A refused write keeps its receipt result fields and adds:

```json
{
  "remote_refusal": {
    "status": 422,
    "message": "Validation Failed: A pull request already exists for owner:branch.",
    "message_cut": false,
    "step": "create"
  }
}
```

`step` is optional and comes only from the dispatcher call that received the
confirmed refusal. Remote message text and response fields cannot choose it.
The supported steps are:

| Verb            | Steps                                                                                                        |
| --------------- | ------------------------------------------------------------------------------------------------------------ |
| `git.pr_open`   | `identity_read`, `repository_read`, `head_ref_read`, `create`                                                |
| `git.pr_review` | `identity_read`, `repository_read`, `pull_request_read`, `review_submit`                                     |
| `git.pr_merge`  | `identity_read`, `repository_read`, `pull_request_read`, `review_decision_read`, `review_list_read`, `merge` |

The reply adds `step=<name>;` immediately before its status detail, and the
existing receipt records the same name in `remote_refusal.step`. Other verbs
retain their existing replies and omit this field. Local policy, identity
mismatch, validation and state refusals do not gain a step. Legacy transports
that return no confirmed API diagnostic also keep their existing shape.

`message` is null when absent. Read verbs, including the issue and pull request
listings and `git.check_log` downloads, gain no operation receipt. Refusals after
a possible effect retain the unknown outcome without this diagnostic record.
Rate limits and other failure classifications keep their existing behavior.
The diagnostic message stays out of audit rows and logs.

Push refusals retain their separate contract: `refusal_case` joins the receipt,
while the credential-stripped `remote_status_line` appears only in the reply.
See ADR-182 Amendments 26 and 30.
