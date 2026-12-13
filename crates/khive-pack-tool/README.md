# Tool registry

`tool.register` creates a tool, skill, plugin or verb by name in the request's
namespace. Registering that name again updates its mutable supplied fields on
the same entity. Names compare without ASCII case; the stored spelling and UUID
remain unchanged.

```text
tool.register(name="echo", source="mcp:example")
tool.register(name="echo", schema={"type":"object"})
tool.describe(tool="echo")
```

The second call stores the schema and returns `created:false`, `updated:true`,
`unchanged:false`. Repeating it with the same schema returns `created:false`,
`updated:false`, `unchanged:true`.

These three flags describe the **registry entity row**. An unchanged row can
still gain capability links or have its search index repaired. A successful
creation returns `created:true`, `updated:false`, `unchanged:false`.

| Field                  | Existing-name behavior                                                            |
| ---------------------- | --------------------------------------------------------------------------------- |
| `kind`                 | Preserve the subtype; a different supplied kind requires a new name.              |
| `description`          | Replace the description and update its search indexes.                            |
| `schema`               | Replace the entire object, including nested members; `{}` stores an empty object. |
| `source`               | Preserve the source; a different supplied source requires a new name.             |
| `side_effect`, `trust` | Replace only with the same or a later value in the orders below.                  |
| `tags`                 | Add extra tags without removing existing extra tags.                              |
| `capabilities`         | Create missing capability concepts and add missing `implements` links.            |
| `body`, `body_ref`     | Replace the body rendition and its content digest when supplied.                  |

Omitted and `null` optional fields preserve existing values. Empty tag and
capability arrays remove nothing. The `tool`, `write` and `external` defaults
apply only when creating a row. Updates preserve the UUID, name spelling,
namespace, creation time, `registered_at` and unrelated stored properties.
An equal row keeps its revision and update timestamp. A concurrent change can
refuse the update or index repair; retry with the current definition. Index
repair checks the live row revision before each text or vector publication, so
a stale retry cannot overwrite indexes from a newer registration.

`body` takes text and `body_ref` takes an existing blob reference; supply at most
one, with an optional `media_type` (default `text/plain`). The body is a
role-keyed rendition of the registry row. `tool.describe` and `tool.suggest`
report `has_body` and `body_size` in bytes. `tool.read(tool, start_line,
end_line)` returns UTF-8 text, its content reference, media type and byte size
when the decision allows it. Line bounds are optional, one-based and inclusive.
Body text is not indexed for `tool.suggest`. Body publication requires the tool
registry on the main backend and a configured blob store (#7804 tracks bodies
following the backend the tool pack is bound to). The registry row and
its body are written separately, so a failed body publication can leave the row
without the requested body.

Changing `source` or `kind` on any existing registration refuses, including
plain `exec:` and `mcp:` registrations and changing one `exec:` path to another.
The refusal names the changed fields and requires registering the different
source or kind under a new name, or, for a source with the same scheme,
correcting it in place with `tool.correct_source`. Equal, omitted and `null` values preserve the
stored fields. A refused correction changes no other fields or capability
links and appends no `tool_registration_changed` event.

Corrections cannot move `side_effect` earlier in `read`, `write`, `egress`,
`irreversible`, or `trust` earlier in `first_party`, `marketplace`, `external`.
This applies to every caller, including an actor other than the original
registrar. A refusal names the field, stored value and passed value, preserves
the row, and appends no `tool_registration_changed` event.

For a legacy row whose stored `side_effect` is absent, null, non-string or
unrecognized, a supplied correction may use `write`, `egress` or `irreversible`,
but not `read`. For an unknown stored `trust`, only `external` is allowed.
Omitted, `null` and unrelated metadata updates preserve these stored values.
Refusals identify the field and stored-state category without echoing arbitrary
legacy text.

Grants pin the registry UUID and a canonical digest of `source`, `side_effect`,
`trust` and `schema`. Changing one of those inputs makes a grant for the old
definition stop matching. The grant row is retained, and policy or the default
decision can still allow the tool. Metadata and capability edits do not change
that digest. Restoring an original `schema` can make an original grant match
again. A `side_effect` or `trust` restoration must obey the same monotonic order;
restoring a looser definition
refuses and leaves its old grant inactive. Registration is not permanent grant
revocation.

`tool.ingest` retains its create-or-return behavior for existing names. For a
`skills:<dir>` source it reads `SKILL.md` in the named directory and its immediate
subdirectories and stores each file as the body. The directory must be under the
import root and server file transfers must be enabled. Existing skills from the
same source receive the current body. Use `tool.register` to correct a stored
definition. Retired registry names still
require a new name; registration does not restore a deleted row.
`tool.restore`, admitted only by a grant on that verb, gives a retired row
back its identity and ends the unpinned grants on its name. Its restore timestamp
advances past every prior decision pinned to that registration, including grants
in another namespace, even after a backward clock step. The write unit rechecks
that cutoff before committing; a changed bound refuses the entire restore with a
retry conflict. Newly approved pinned grants advance past the restored timestamp
so a backward clock does not invalidate the new approval. Timestamp exhaustion
refuses without changing the registration or grant.
A partial `(registry_id, decided_at)` index keeps the cross-namespace cutoff lookup
on that registration's pinned decisions; schema installation adds it idempotently.
Public generic deletion refuses registry rows in both soft and hard modes,
including atomic preparation. Direct Rust and store maintenance APIs remain
within the embedder's trust boundary.

`tool.call(tool, args)` takes the decision `tool.check` gives the caller,
records it, and on `allow` runs the row's target. A `khive:` row runs its verb
through the verb registry under the caller's identity, so the gate checks that
verb as it checks a direct call. An `mcp:` row runs its tool through the mount
of that server; a server with no mount, or a tool the mount's pinned catalog does
not list, is refused, and a mounted call that was sent and may have been applied
before it failed reports `outcome: "unknown"`. `exec:` and `skills:` rows are
refused with a named code. A counted grant's use is spent before the dispatch. Each call
allowed at its decision appends one `tool_called` event that carries neither
the arguments nor the result, and a refusal after the decision names that event
as `receipt_id`.

See [ADR-180](../../docs/adr/ADR-180-tool-pack.md) for registry, grant and call semantics.
