# Supersede census query prerequisites

These SQL assets prepare the read-only census required by
[ADR-021 Delta 4 rule 4](../../../../docs/adr/ADR-021-memory-pack.md).
They are not a public verb. Core migration V72 installs the three supporting
indexes during ordinary database startup.

## Index ownership

The three indexes cover the core `notes` and `graph_edges` tables. They belong to
core DB migration ownership, following the Schedule and Comm indexes in migrations
51 and 52. Memory's pack schema plan owns its ANN epoch table; it does not own
these core tables. Migration `072-memory-supersede-census-indexes.sql` installs them without
changing domain rows. Fresh/direct-store notes and graph DDL carry identical
definitions. Migration replay preserves existing index trees and the ledger.

## Pages and accounting

| SQL file                               | Parameters                                                                                          | Internal columns                                    |
| -------------------------------------- | --------------------------------------------------------------------------------------------------- | --------------------------------------------------- |
| `memory-supersede-census-carriers.sql` | readable namespace, exclusive ID or empty string, remaining budget                                  | ID, namespace, version, stored string or null       |
| `memory-supersede-census-edges.sql`    | readable namespace, exclusive ID or empty string, remaining budget                                  | ID, namespace, source ID, target ID, target backend |
| `memory-supersede-census-targets.sql`  | inclusive prefix start, exclusive prefix end, exclusive target ID or empty string, remaining budget | ID, namespace, deletion timestamp                   |

Every returned row spends one unit, including carriers without an honored value,
local or owned targets, and candidates that later produce no finding. The queries
do not filter these rows by the eventual finding predicate. Target pages include
soft-deleted memory rows. Edge and carrier pages include only live rows.

The consumer supplies a remaining budget in `1..=1000`. The SQL also guards the
limit itself: zero, negative, excessive, non-integer and null limits return no
rows, never SQLite's unbounded negative-limit behavior. A public consumer must
validate its arguments before these queries; this guard is not its error API.

There is no extra lookahead row. A full page retains its last ID as an internal
resume position and may require an empty final query to establish exhaustion.
A short page establishes exhaustion for that population. Endpoint lookups,
carrier revalidation and any lookahead in the future traversal spend additional
budget. Prefetch from another namespace or scan phase also spends budget.
The traversal cannot reset the budget per query or count only emitted findings.

The target query has separate guarded first-page and continuation arms. Each
arm has one lower index seek bound, so a continuation does not rescan earlier
matches in the prefix. Its internal target boundary must be at or above the
prefix start. Invalid earlier boundaries return no rows. The consumer derives
prefix bounds from the exact honored property spelling, using the existing
restore implementation as the reference. Complete UUIDs use an exact by-ID
lookup and do not need a prefix walk.

`INDEXED BY` makes absent indexes a query error instead of silently falling back
to an unbounded scan. Query-plan and VM-step regression sources check ordered
seeks and growth controls. They still require native execution by the owner.

## Memory consumer seam

The public `khive_db::memory_census` module constructs the exact statements as
`SqlStatement` values: `carrier_page`, `edge_page`, `target_page`, and the single
live-row `carrier` recheck. These functions execute nothing and provide no
policy, masking, or cursor. The Runtime consumer uses its own `SqlReader`,
charges the shared row budget, and protects the returned target IDs. It also
checks a resumed carrier's exact namespace, version, and stored value before
using a hidden prefix boundary. No storage trait change is required.

Only a namespace already in the caller's visible set may reach a carrier or edge
query. The handler must not substitute the writable or owned sets. Target pages
are internal evidence for the accepted comparison and deliberately carry raw
IDs and namespaces. Before returning a finding, the handler prints an unreadable
source or target namespace only as `unreadable`, preserves the readable carrier's
stored value, and exposes no expanded hidden target ID. The empty owned-list
comparison is unchanged: own carrier/edge namespace and `local` are permitted;
an otherwise foreign owned namespace remains a finding.

These pages do not implement the outward protected cursor. They also do not
implement the global merge of readable namespaces and edge/carrier populations,
cross-backend endpoint resolution, or concurrent carrier-change revalidation.
The later traversal must preserve the accepted ID order while charging its
prefetch and keeping any hidden target boundary protected. A full prefix can span
arbitrarily many pages; no consumer may exhaust it inside one request.

The test-only `Page` adapter shows row accounting and conservative internal
continuation over the exact SQL. It is not an outward wire type. All fixtures use
private in-memory SQLite and synthetic identifiers. No production data repair or
record mutation is part of the census.
