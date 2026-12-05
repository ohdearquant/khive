# Read parameter declaration guard

The `gate_operation_census` test pins the declared parameter names, type hints and
required flags of every registered operation classified as `Read`. The baseline
in `tests/fixtures/read-parameter-signatures.json` contains 112 handlers and 480
parameters, derived from the literal `HandlerDef` and `ParamDef` declarations at
`a4d5ca7b3715cdf7f0bcb4f7dae0e4acc92e00c1`. Shared constants and constant parameter
constructors are expanded from their definitions. No handler was dispatched to
produce this baseline.

The guard complements the existing exact-name classification census. It covers
public verbs and internal handlers, including the read-classified assertives that
read-only admission already excludes. `authorize.visible` is a Runtime policy
pseudo-operation without a handler declaration and is excluded. Optional packs
remain in the baseline; each linked optional pack is checked when its feature is
enabled. The classifier-wide baseline check catches a new read name even when
that pack is not linked in the current build.

A changed declaration fails with the affected handler names. Before updating its
entry, inspect the parameter's handler branches and helpers for writes. Record the
finding and any necessary classification or admission change with that source
change. Do not refresh the entire baseline merely to make the test pass. Parameter
order and prose-only description changes do not affect this comparison.

## Semantic review remains incomplete

This guard is a declaration baseline, not certification that every existing
parameter is write-free. Issue [#7059](https://github.com/ohdearquant/khive/issues/7059)
still requires the complete parameter-effect audit and any resulting fixes.
Changes to behavior behind an unchanged declaration, nested object members, and
undeclared compatibility arguments are outside this guard. Those still require
source review.

The bounded source checks accompanying the baseline established the following
specific observations at the pinned revision:

| Handler           | Parameters checked                           | Source observation                                                                                                                        |
| ----------------- | -------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------- |
| `session.resume`  | `id`                                         | `handlers/resume.rs::handle_resume` fetches the session through the core store and renders it.                                            |
| `session.export`  | `id`, `format`                               | `handlers/export.rs::handle_export` fetches and serializes the record; it does not write a file.                                          |
| `brain.config`    | `parameter`                                  | `handlers/brain_handlers.rs::handle_config` selects a posterior from locked state and renders it.                                         |
| `brain.resolve`   | `actor`, `namespace`, `consumer_kind`        | `handlers/brain_handlers.rs::handle_resolve` reads binding resolution; these parameters do not create a profile or binding.               |
| `knowledge.fold`  | all six declared parameters                  | `knowledge/fold_handler.rs::fold` validates and computes a greedy selection without using its Runtime or token.                           |
| `tool.list`       | `include_decision` and its dependent `actor` | `handlers.rs::list_rows` calls `policy::decide`, which reads policy and grant rows; it does not call the receipt-writing decision helper. |
| `charter.compile` | `source`, `domain`                           | `pack.rs::compile` reads the registry and computes a definition; publication is a separate handler.                                       |
| `comm.probe`      | `actor`, `since_us`, `stale_minutes`         | `handlers/probe_cursor.rs::handle_probe` validates the mailbox view and reads its bounded page and count; it does not mark messages read. |

Each source path above is within the correspondingly named pack crate. These
observations do not extend to every transitive initialization or audit effect.

The existing `Read` contract permits incidental audit, cache and maintenance
effects; it is not a physical read-only guarantee. This change does not alter that
contract, the side-effecting assertive exclusions, or either entry point's
`save_to` refusal. See
[`operation-access.md`](../../khive-gate/docs/api/operation-access.md),
`VerbRegistry::is_reviewed_read_only_operation` and
`VerbRegistry::SIDE_EFFECTING_ASSERTIVE_VERBS` in Runtime's `pack/catalog.rs`.

## Validation

Run the existing census target both with default features and with the linked
optional packs. The target contains the two existing classification tests and
three parameter guard tests; a zero-test result is not evidence of coverage.

```sh
cargo test -p kkernel --test gate_operation_census -- --nocapture
cargo test -p kkernel --test gate_operation_census --features pack-agent,pack-telemetry,pack-web,pack-formal,pack-moodboard -- --nocapture
```

The synthetic metadata control checks that an added parameter, a changed type, a
changed required flag, and an added read handler each fail the same comparison
used for the registered handlers. It dispatches no operation.
