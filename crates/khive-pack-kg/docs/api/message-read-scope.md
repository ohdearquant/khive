# Generic message-read scope

This record describes the shipped generic-read behavior from #3763 and qualifies
[ADR-007](../../../../docs/adr/ADR-007-namespace.md) and
[ADR-089](../../../../docs/adr/ADR-089-context-verb.md). Message notes keep their ordinary
stored namespace. Their read view additionally follows the caller's mailbox.

## Caller and message copies

`KhiveRuntime::authorize_mailbox_view` receives the dispatch-authorized caller token, verb
and original arguments. `get`, `search`, `list`, `neighbors`, `context` and `query` use the caller's
own view and have no cross-actor selector. Changing a namespace or knowing a full UUID
does not select another actor's messages. Delegated mailbox selection belongs to the
separately authorized comm read methods.

`MailboxView::permits_message_note` accepts non-message notes unchanged. For messages it
accepts inbound copies whose `to_actor` matches the view and outbound copies whose
`from_actor` matches it. Only the non-delegated anonymous `local` caller retains the
documented legacy unattributed local pool. Named actors do not inherit that pool.
`MailboxView::note_scope` expresses the same partition for store-side filtering.

GQL and SPARQL queries apply that partition inside their compiled SQL, before
matching, projection, ordering and pagination. Both granular message matches and
broad note matches exclude other actors' message copies, including quarantine
content and references. Ordinary notes retain their existing query behavior.
Synthetic observation targets and graph edges use the same message view; a
recursive path cannot pass through a hidden message. A hidden message does not
consume page capacity or cause a continuation flag.

The public runtime `query` and `query_with_metadata` methods also derive their
own-mailbox scope from the supplied token. Compiler options and query text cannot
select another actor. The compiler itself only constructs SQL from an explicitly
provided scope; it does not authenticate callers. Query remains a single-backend
operation and does not search other configured note stores.

Generic `get` returns not found for an unreadable message copy or a direct edge reference
to one. Its annotations exclude unreadable messages. Note searches apply the view even
for a broad `kind="note"` request, before returning hits. Graph reads check message
origins and endpoints before rendering them, including endpoints whose message note is
now a tombstone. `context` still requires explicit anchors to be live visible entities;
mailbox filtering does not make a note a valid explicit anchor. Entity and other non-message
records retain their existing read rules.

## Sender and recipient list filters

For each stored message note, `list` compares `from` with the string in
`properties.from_actor` and `to` with the string in `properties.to_actor`. If the
corresponding actor field is absent, null or not a JSON string, the filter uses
that note's legacy `properties.from` or `properties.to` string. If neither field
contains a string, the comparison value is empty. An actor string, including an
empty or whitespace-only string, takes precedence. Comparisons are exact and
case-sensitive: they do not trim, resolve aliases or fall back to `note.namespace`.

The stored row's kind controls this preference, including messages encountered
by a broad `kind="note"` list. Non-message notes retain their legacy-property
string comparison even if they contain actor-shaped fields. Omitted or null
filter arguments impose no endpoint filter; an empty string is an exact filter.

These filters narrow the already-authorized mailbox view. They cannot select
another actor's mailbox or admit a row rejected by its routing fields. The same
rule applies before pagination in ordinary offset, UUID cursor and keyed-note
lists, including `after_key`. Existing scan caps and continuation rules remain
unchanged; filtering by an actor is not a bound on scan work.

Filtering does not rewrite returned notes. KG list responses retain their stored
properties. Comm's separate message renderer uses a string sender actor or the
note namespace for `from`, and the stored recipient actor value or null for `to`.
The list filters therefore do not promise identical legacy display values across
those APIs.

## Prefixes and configured backends

Full-ID KG reads can resolve through `VerbRegistry::resolve_kg_read_by_id`, which checks
the configured entity/note backend inventory with the original token. Choosing an owning
backend selects storage; it does not mint a different caller identity or grant a message
view. Single-runtime registration keeps its existing resolver behavior, and these read
helpers do not reroute mutations or pack-private records.

Short-prefix ambiguity samples are bounded. Withholding message candidates from a sample
cannot establish that the remaining candidate is globally unique. Message-related prefix
refusals require a full UUID and direct the caller to `comm.inbox` rather than publishing
unreadable candidates or claiming the filtered sample is complete. Ordinary non-message
prefix ambiguity retains its declared behavior.

## Library preconditions and snapshot limits

`VerbRegistry::neighbors_for_kg_read` and its directed/entity-kind variants verify a live
origin across the configured KG read inventory before expanding the graph. An absent
origin is not found; a full-ID origin outside the graph's visible namespaces can still
have in-scope edges. Message origin and endpoint filtering remains the calling handler's
responsibility.

The public `KhiveRuntime::neighbors_for_resolved_kg_read` and
`neighbors_for_resolved_kg_read_with_entity_kinds` helpers assume that the caller has
already verified the live origin and applied its record-kind read scope. They are not an
authorization or mailbox-filtering shortcut. Preserve the original caller token for
adjacency and enrichment. `KgNeighborRead::namespace` may select only a namespace already
in that token's visible set; an invisible selection is refused. Shared query, projection,
kind and cursor options filter that scope rather than widening it.

Origin resolution, adjacency, deletion screening, endpoint policy checks and record
hydration are separate reads. They do not promise an atomic snapshot against concurrent
record deletion or replacement. Missing entity-kind hints still require a message check
on the owning note backend; the presence of an ordinary entity-kind hint can reuse the
existing graph screen without another message lookup.

## Bounded graph scans and continuation

Limited `neighbors` reads refill independently in each visible namespace when mailbox
filtering leaves too few admitted neighbors. `context` does the same for each expanded
node. Windows double up to 10,000 candidates, then merge and deduplicate admitted rows.
Candidate work includes all visible namespaces and repeated refill windows; a small
output limit or `context` character budget is not a bound on that work.

For limited `neighbors`, `scan_incomplete: true` means the emitted page ends at a
scan cap boundary. That page carries an encrypted `next_after`, even when no
neighbors were admitted. A full page with an extra admitted row uses the ordinary
visible JSON cursor based on its last returned row and omits `scan_incomplete`,
even if a namespace reached its cap. Neither cursor exposes a screened message.
Pass `next_after` unchanged as `after` with an explicit `limit` and the same query
and caller scope. See [neighbor scan continuations](../../README.md#neighbor-scan-continuations).
For `context`, `scan_incomplete` still denotes a capped graph scan, separately from
its output-budget `truncated` flag. `context` has no scan cursor, so repeating the
same capped request does not guarantee progress.

## Coordinator integration and implementation pointers

Coordinated note search must carry the gate-authorized caller token and original arguments
through backend search and hydration. Each backend still performs its existing namespace
admission checks. The compatibility fallback refuses scoped note search when a coordinator
only implements the older namespace-based method; entity search retains that fallback.
See the [coordinator contract](../../../khive-mcp/docs/api/coordinator.md).

The relevant source seams are `khive-runtime/src/mailbox_view.rs`, `kg_read.rs`,
`operations.rs` and `pack.rs`; `khive-pack-kg/src/handlers/get.rs`, `search.rs`, `graph.rs`,
`context.rs` and `message_scope.rs`; and `kkernel/src/coordinator/dispatch.rs` and
`service.rs`. Existing regression coverage lives in `message_search_get_scope.rs`,
`message_graph_scope.rs` and `list_mailbox_scan_cursor.rs` under `khive-pack-kg/tests`.
