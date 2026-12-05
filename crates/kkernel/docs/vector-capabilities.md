# Vector capabilities

`kkernel vector capabilities` reports the compiled SQLite vector backend in JSON.
Add `--human` for text output. `--engine` is a display label; `--db` remains accepted
for compatibility and is never opened by this command.

`supports_entity_filter: true` describes canonical entity-kind/type filtering and
live-entity eligibility in the SQLite backend. It is independent of
`supports_filter: false`, which describes the broader generic filtering contract.
The report does not establish that a particular vector handle has an authoritative
same-backend entity binding. An activated entity-filtered read still checks that
binding; a standalone unbound handle refuses the read.

The command performs no search, schema initialization or capability measurement.
Its source parity test compares the complete report with the backend's capability
structure; native filter behavior and cost require the separate stored-data tests.
