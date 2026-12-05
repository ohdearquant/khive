# Optional event-count cross

`brain.event_counts(group_by=["verb","actor"], since=..., until=...)` adds
`counts_by_verb_and_actor`, a nested `{verb: {actor: count}}` map in that
dimension order. Omission or null emits no grouping, and an empty window
for the verb-and-actor view emits `{}`. The supported ordered arrays are
`["verb","actor"]`, `["verb","error_class"]`, and
`["from_status","to_status","actor"]`. Reversed, repeated,
unknown, or other dimensions, wrong lengths, and non-array values are invalid.

For the verb-and-actor view, the outer key is the event verb and inner actor
keys follow `counts_by_actor`:
default caller scope coalesces its permitted historical aliases, while explicit
actor and aggregate reads preserve raw stored labels. Dots and colons remain
ordinary characters in separate keys; there is no delimiter encoding.

All existing authorization and filtering happens before grouping. A foreign
actor must be visible; all-actor access still requires the serving runtime's
fleet-reader allowlist and cannot be combined with an actor filter. Only the
selected namespace and half-open time window contribute.

When the existing event window is truncated, the response contains only
`counts_by_verb_and_actor_page_scoped`, not the normal cross key. The group map
uses the same fetched events as every marginal. No additional cell cap or
budget exists: limits count events, and occupied cells cannot outnumber events.
The cross can have more keys than a marginal without being independently
truncated. `window_event_total` is still counted independently of the row read.

Use `kind="audit"` for a dispatch-audit census. The kind filter applies before
the cap; the unfiltered audit/non-audit budget split is not needed for that
single-kind path. Use `exhaustive=true` when a sampled aggregate is insufficient;
it retains the existing safety limit and live-view consistency caveat.

```text
request(ops='brain.event_counts(since="2026-09-01T00:00:00Z", until="2026-09-02T00:00:00Z", kind="audit", group_by=["verb","actor"], exhaustive=true)')
```

Counts consume the original operator request-read budget
(`KHIVE_REQUEST_READ_TIMEOUT_SECS`, default 30 seconds, maximum 86400), retaining
any earlier caller deadline across legacy and events stores and every page of
an exhaustive count. Scalar/grouped count RPCs and `QueryEvents` pages use that
original client deadline. This applies to every forwarded `QueryEvents` caller,
including bounded counts and other event-store page reads. Appends, `GetEvent`
and `QueryEventPage` retain their 10-second transport timeout. No deadline or
clock value crosses the socket.
The daemon stops and settles the read when the caller's budget expires and the
connection closes, using the existing SQLite interrupt/join path. It does not
enforce an independent deadline or renew the allowance at receipt.

A client read timeout remains a typed storage error naming the budget, with no
partial successful aggregate. Count RPC admission failures retain their actual
wait duration and pool identity; remote `QueryEvents` errors retain their existing
mapping. Both remain subject to the existing retry classifier.
The existing hard-cap exception is unchanged: if a worker ignores interruption,
it can remain unrecovered and retain admission; a timeout alone does not prove
that its pool recovered. The events protocol is version 6, so clients and daemons
must agree on that version; version skew is refused without replay or downgrade.
An older version-6 client still imposes its fixed 10-second page timeout, even
against an updated daemon. The page deadline change therefore requires updating
the caller. Page/window/frame caps, admission waits and settlement bounds remain
independent limits.

## GTD lifecycle groups

`group_by=["from_status","to_status","actor"]` returns
`counts_by_transition_and_actor`, an array of rows with those three fields and
`count`. A new assignment has `from_status: null` and an initial `to_status`.
A known change with no recorded actor has `actor: null`. Each committed
status change contributes once from its typed event. Replays, same-status
assertions, date-only edits and repairs add zero transitions.

`missing_transition_evidence` reports the count of selected historical GTD
audit rows with unknown commit and transition facts. The reader leaves the
status pair unknown for these rows. A confirmed denial before the handler
does not contribute. Request diagnostics that link to committed evidence do
not count a second time. `settlement_unknown_count` counts current diagnostics
where a writer could not confirm settlement. Missing evidence and unknown
settlement both leave a committed change unestablished.
`withheld_gtd_write_event_count` separately counts confirmed events outside the
diagnostic namespace. Those diagnostics retain no foreign event IDs or
namespace names. When truncated, all GTD grouping keys use the `_page_scoped`
suffix and describe the fetched event sample.

`scope.gtd_write_coverage: "uncovered_separate_gtd_store"` means the loaded GTD
pack writes to a separate store outside the authorized Brain reader's coverage.

## Failed audit classes

Non-success `audit` events (`error` or `denied`) contribute to
`counts_by_error_class`, a map keyed by the exact known `payload.error_class`
token. The vocabulary is `policy_refusal`, `gate_refusal`, `invalid_params`,
`not_found_or_not_addressed`, `deadline_exceeded`, `admission_exhausted`,
`conflict`, `unsupported`, `configuration`, `storage`, `unavailable`, and
`internal`. The classification is informational; it does not change retry or
domain-disposition policy.

Historical rows without that field, malformed values, and unknown future tokens
contribute only to `unclassified_error_count`. They are not relabeled `internal`,
and their stored payloads are not changed. Successful audit events and all
non-audit events contribute to neither field, even if their payload contains an
`error_class` field.

Both fields are omitted when the fetched rows contain no failed audit event.
Otherwise the map may be empty and the unclassified count may be zero. If the
window is truncated, only `counts_by_error_class_page_scoped` and
`unclassified_error_count_page_scoped` are emitted. They cover the same fetched
rows and retain the same namespace, actor, kind, time, and request-budget scope
as the other aggregates; `window_event_total` is not a failed-audit total.

### Failed classes by verb

`brain.event_counts(group_by=["verb","error_class"], since=..., until=...)`
adds `counts_by_verb_and_error_class`, a nested `{verb: {error_class: count}}`
map. Only non-success audit rows contribute, including denied rows. Known
class tokens are the same closed vocabulary as `counts_by_error_class`.
Missing, malformed and unknown classes use the inner key `unclassified`;
their stored payloads remain unchanged. Success and non-audit rows do not
contribute, even when they carry a class token.

For each known class, summing its cells across verbs equals the existing
`counts_by_error_class` marginal. The sum of `unclassified` cells equals
`unclassified_error_count`. The requested map is `{}` when the selection
contains no failed audits, including an empty selection; this does not change
the existing omission of the flat error fields in that case. Omission or null
`group_by` adds no cross. Existing flat keys and the other grouping modes are
unchanged.

A truncated read emits `counts_by_verb_and_error_class_page_scoped` instead
of the unsuffixed key. The cross and error marginals use the same fetched rows,
including under verb, kind, actor, namespace and time filters. Grouping adds
no separate cell cap or authorization path and does not change exhaustive
walks, row limits or read budgets. Only the exact ordered pair is accepted;
reversed, repeated or unknown dimensions remain invalid.
