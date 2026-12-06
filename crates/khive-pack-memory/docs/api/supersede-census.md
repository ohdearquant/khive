# Stored supersede census

`memory.supersede_census(cursor?)` reads stored supersedes without changing them.
It reports local memory targets whose namespace differs from the edge or carrier
namespace and from `local`, following ADR-021 Delta 4 rule 4.

```text
memory.supersede_census()
memory.supersede_census(cursor="<next_cursor from the previous page>")
```

The ordinary request `namespace` override narrows the readable source namespace.
Without that override, the census uses the caller's resolved readable namespaces.
Ownership does not widen this set. Targets in declared owned namespaces are still
listed; such a supersede may have been an intentional owned-namespace write.

Each response has `findings`, `examined`, `next_cursor`, and `notice`. A page has a
fixed budget of 1,000 charged rows or probes, including nonfindings, endpoint
lookups, rechecks and lookahead. There is no caller-supplied limit. An empty
`findings` array can have a non-null `next_cursor`; continue until that field is
null. The cursor is opaque and bound to the issuing process, backend, caller and
effective read scope. If it becomes unavailable after a restart, deploy or scope
change, start again without a cursor. A changed resumed carrier or edge also
requires restarting the census.

| `kind`           | Evidence                                                                            |
| ---------------- | ----------------------------------------------------------------------------------- |
| `property`       | `carrier_id`, `carrier_namespace`, the exact `stored_value`, and `target_namespace` |
| `edge`           | `edge_id`, `edge_namespace`, `source_namespace`, and `target_namespace`             |
| `remote_target`  | Only `edge_id` and `edge_namespace`; the remote target was not checked              |
| `local_dangling` | Only `edge_id` and `edge_namespace`; the local target is absent                     |

A namespace the caller cannot read is the literal `unreadable`. An absent local
source on a listed edge uses the same placeholder. The response does not add
endpoint IDs or expanded prefix-target IDs. The readable carrier's original
stored value is retained.

Property targets include every matching stored memory row, including soft-deleted
targets. A prefix can therefore produce several findings and span several pages.
Soft-deleted carriers are excluded. A valid local target in the carrier or edge
namespace, or in `local`, produces no finding. A remote target is never resolved
against the local database, even when a local row has the same ID.

The census does not run recall, embedding, pruning, repair or graph writes. It
leaves stored supersedes intact; ordinary request authorization and dispatch
auditing still apply. Removing an edge or clearing a property is a separate,
authorized decision by the caller.
