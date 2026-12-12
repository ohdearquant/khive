# Gate audit events

`AuditEvent` is the stable record emitted once for each gate consultation, both to structured
tracing and, when configured, to the runtime event store.

## Stable JSON fields

| Field                        | Meaning                                                                  |
| ---------------------------- | ------------------------------------------------------------------------ |
| `timestamp`                  | UTC consultation time, RFC 3339 in JSON                                  |
| `actor`, `namespace`, `verb` | request identity and operation                                           |
| `decision`                   | lowercase `"allow"`, `"deny"`, or `"gate_unavailable"`                   |
| `deny_reason`                | present only for a denial                                                |
| `obligations`                | policy obligations on allow; always `[]` on deny or gate unavailability  |
| `gate_impl`                  | backend name from `Gate::impl_name`                                      |
| `session_id`                 | request-context correlation token when present                           |
| `op_index`                   | zero-based parser position within the request, or `null` when unknown    |
| `ref_resolution`             | `"literal"` or `"resolved"`, or `null` together with an unknown position |

Field names are a public wire contract. Adding a field is compatible; removing or renaming one
requires an architectural compatibility decision. `obligations` is always serialized so non-Rust
consumers never need to distinguish absence from an empty array.

## `AuditEvent::from_check`

The constructor copies actor, namespace, verb, backend name, and optional session ID from the
request, uses the request-context timestamp when supplied (stamping the current UTC time only when it is absent), and projects the decision. Allow carries its obligations and
no deny reason; deny carries its reason and an empty obligation array.

## `AuditEvent::gate_unavailable`

The constructor preserves the request identity, namespace, verb, timestamp, optional session ID,
and gate implementation while recording `decision="gate_unavailable"`, no deny reason, and an
empty obligation array. Runtime dispatch persists this envelope with `EventOutcome::Error` before
returning `RuntimeError::GateUnavailable` without invoking the operation.

## Operation provenance

The composed-request runner supplies both operation fields through a scoped context.
Single operations record index `0`. Batch operations keep their parser position even
when they finish or persist in a different order. A chain operation records `resolved`
only when an argument consumed a `$prev` reference; its first literal operation and
later operations without references record `literal`.

The same fields are persisted as event columns and exposed by event `list` and `get`.
They do not add a filter or change request-group correlation. Historical rows and
non-request producers have no proven parser position: both values are `null`, never
an invented `0`/`literal`. Deserializing an older audit envelope with absent fields
preserves that unknown state. The runtime attaches known provenance after constructing
the gate envelope; direct `from_check` and `gate_unavailable` calls default to unknown.

Events capture provenance before being queued for persistence. Nested awaited work
retains the originating operation; spawned background tasks do not inherit the scope.
Explicitly deferred transactional producers can carry an owned attribution snapshot.
Reusable token-scoped event stores do not retain an operation position between calls.
No argument values or argument digests are added by these fields.

## Namespace binding observations

With `[gate].namespace_binding_mode = "observe"` (see the crate README), an allowed request
that a namespace binding would refuse is still allowed, and the audit row the runtime's verb
dispatcher persists for it says so in a top-level payload field. `AuditEvent` and its
`gate.check` tracing line do not carry this field:

```json
{ "would_refuse": [{ "actor": "lambda:b", "namespace": "lambda:a", "access": "write" }] }
```

- `actor` is the caller's label (`ActorRef::label`), `namespace` the bound namespace, and `access` is `"read"`
  for a namespace of the request's read set or `"write"` for its write namespace.
- `would_refuse` is computed from the request alone and does not depend on what the
  operation returned. It is omitted when empty, so a deployment without bindings writes the
  same rows as before.
- Under `namespace_binding_mode = "enforce"` such a request is refused as
  `namespace_not_bound` and its audit row is a denial. Neither `would_refuse` nor
  `would_refuse_by_id` is written in that mode.

The runtime's verb dispatcher adds one more top-level payload field after a successful
call, for records the request did not name:

```json
{ "would_refuse_by_id": [{ "actor": "lambda:b", "namespace": "lambda:a", "access": "read", "record_id": "6f1c...", "parameter": "id" }] }
```

- A record is any object of the call's result that carries a string `id` and a string
  `namespace`. A record of a bound namespace outside the request's read set is a read.
  For an operation that writes, a record an argument named (the whole id, or a prefix of
  at least 8 characters) outside the request's write namespace is a write.
- `parameter` names the argument that named the record, and is absent when none did.
- A record whose result object omits its namespace is not seen.

A row carrying either field is always written, also where successful rows of that verb
are otherwise omitted or sampled.

## Client working directory (anonymous rows)

An audit row the runtime's verb dispatcher writes for the anonymous caller (`anonymous:local`)
carries one more top-level payload field when the request reached the daemon with a
`client_cwd` frame field (khive-runtime `docs/api/daemon.md`):

```json
{ "client_cwd": { "path": "/home/dev/scratch", "cut": false } }
```

- `path` is the directory the client process reported, as text, with every control (`Cc`),
  format (`Cf`), line separator (`Zl`) and paragraph separator (`Zp`) character removed, then
  cut at a character boundary to 512 bytes. `cut` is `true` when that cut removed anything.
- Only anonymous rows carry it. A row for an attributed actor never does, whatever the client
  sent: its actor already says who called.
- The gate ignores this field when deciding access. The token and the audited operation’s own
  result omit it. Event-page reads can return it in the audit payload.
- It is absent when the client did not send the field (an older client, or a frame built
  without it) and on rows written by a process dispatching in place, without the daemon.

The value is a path on the machine where the client ran, which can name a person or a project.
All unattributed clients share the `anonymous:local` actor. Their default event-page reads can
return directories reported by other unattributed clients in a visible namespace. Callers who can
see that actor may also select it explicitly with `actor="anonymous:local"`. A caller listed in
`brain.fleet_readers` may use `all_actors=true` to remove the actor filter. Each of these reads
still requires access to the event’s namespace. Anyone who can read the store file directly can
also read the value.
