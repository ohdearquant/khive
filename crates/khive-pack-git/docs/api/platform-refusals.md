# Platform refusals

A platform API refusal keeps the existing `remote_refused` reason and adds its
HTTP status and available message. For example, a read can return
`remote_refused: status 404: Not Found`. A write includes its receipt identifier:

```text
remote_refused; receipt_id=<id>: status 422: Validation Failed: A pull request already exists for owner:branch.
```

The message combines the platform's top-level JSON `message` and its `errors`
entries. The transport normalizes whitespace, removes hidden characters and
redacts the call's credential, platform-shaped tokens and URL userinfo before
retaining at most 1,000 Unicode scalar values. A longer message ends with
`[cut at 1000 characters]` in the reply. When no usable message exists, only
`status <N>` is added. Response headers and other body fields are omitted.

A confirmed platform API refusal reports `domain_disposition: not_committed`.
A refused write keeps its receipt result fields and adds:

```json
{
  "remote_refusal": {
    "status": 422,
    "message": "Validation Failed: A pull request already exists for owner:branch.",
    "message_cut": false
  }
}
```

`message` is null when absent. Read verbs, including the issue and pull request
listings and `git.check_log` downloads, gain no operation receipt. Refusals after
a possible effect retain the unknown outcome without this diagnostic record.
Rate limits and other failure classifications keep their existing behavior.
The diagnostic message stays out of audit rows and logs.

Push refusals retain their separate contract: `refusal_case` joins the receipt,
while the credential-stripped `remote_status_line` appears only in the reply.
See ADR-182 Amendments 26 and 30.
