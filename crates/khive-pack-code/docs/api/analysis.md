# Code map analysis

The three analysis reads use an explicit `db` path to an existing dedicated code
map. They share the production-target exclusion and native guarded read-only
open. They create no database, run no migration and write no rows. Targets must
already use rollback DELETE mode; settle an older WAL map through the existing
`code.ingest` path before analyzing it. Registered `map` names and the MCP project
selector are not parameters of these reads.

The reused read-only constructor requires exactly one link to the main database
file. A map with additional hard links is refused before analysis admission.

```text
code.coupling(db="/absolute/maps/source.db", level="module", top_n=50)
code.health(db="/absolute/maps/source.db", top_n=10)
code.cycles(db="/absolute/maps/source.db", limit=20, max_members=100)
```

All numeric parameters require JSON integers in their closed ranges. Null,
strings, floats and out-of-range values refuse before opening the database.
Unknown parameters also refuse.

| Read            | Parameter     | Range  | Default |
| --------------- | ------------- | ------ | ------- |
| `code.coupling` | `top_n`       | 1–500  | 50      |
| `code.health`   | `top_n`       | 1–100  | 10      |
| `code.cycles`   | `limit`       | 1–100  | 20      |
| `code.cycles`   | `max_members` | 1–1000 | 100     |

Coupling returns `{level, rows}`. Each row has `entity_id`, `name`, `fan_in` and
`fan_out`. Module degrees count live module-to-module `depends_on` edges. Project
degrees count distinct other live project neighbors, combining direct project
edges with module edges witnessed by direct `project contains module` membership.
Multiple witnesses count once and intra-project dependencies do not count.
Projects without a live module do not appear as rows. Rows sort by total degree
descending, then module ID or project name ascending; equal project names break
by ID. `top_n` limits returned rows without changing the graph being measured.

Health returns `entities_by_kind`, `edges_by_relation`, `coupling_outliers`,
`dead_module_candidate_count` and `cyclic_component_count`. Kind counts use the
stored base kind: code modules and declarations count as `concept`. Relation
counts include relations outside the dependency traversal. An edge contributes
only when it and both local entity endpoints are live. Coupling outliers reuse
module degrees; a dead-module candidate has no incoming module dependency, which
is evidence for review rather than proof that the source is unused.

Cycles returns `{components}`. Each component has its full `member_count`, a
`truncated` flag and `members` carrying `entity_id` and `name`. Singleton self-loops
are cyclic; ordinary singleton vertices are not. Components sort by full size
descending, then smallest ID; members sort by ID. `limit` and `max_members` bound
the response without changing cycle detection. The iterative SCC helper is also
available as `khive_pack_code::cyclic_components` for in-process consumers.

Each call captures its graph in one short read transaction. Health's grouped
counts share that snapshot. Ranking and cycle detection run after the transaction
commits and perform no further database reads. All three reads share one
fail-fast analysis guard per verified physical main-file identity, so a concurrent
analysis of the same file receives a busy error naming the target. Another map
has an independent guard.

These results exclude soft-deleted entities and edges, including live edges whose
endpoint is deleted. Cross-backend edges do not resolve to local map endpoints.
They analyze the stored map; source coverage and import-scope limitations still
apply as described in [the code ontology](../code-ontology.md).
