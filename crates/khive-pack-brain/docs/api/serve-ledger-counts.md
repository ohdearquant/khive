# Daily recall serve ledger

Set `include_serve_ledger=true` on `brain.event_counts` to include a
`serve_ledger` section. Its unit, `committed_recall_target_row`, counts one
persisted recall target for each distinct ledger row. The section names its
namespace and half-open window. It groups rows by UTC date, resolved actor,
the ledger's accounting profile ID, and the stored serve attribution.

| Input        | Serve ledger behavior                                                                        |
| ------------ | -------------------------------------------------------------------------------------------- |
| `since`      | Inclusive lower bound on `served_at`.                                                        |
| `until`      | Exclusive upper bound on `served_at`. Defaults to the same instant as events.                |
| `namespace`  | The single authorized namespace reported in the section.                                     |
| `actor`      | The existing actor scope. Default and explicit actor reads exclude rows with unknown actors. |
| `all_actors` | Existing fleet-reader authority. Includes rows with unknown actors.                          |
| `kind`       | Omit or pass `recall_executed`. Other values are refused with the opt-in.                    |
| `group_by`   | Selects the event aggregation. The ledger grouping is fixed.                                 |
| `exhaustive` | Selects the event aggregation mode. The ledger read is always exact or refused.              |
| `verb`       | Unsupported and refused.                                                                     |

A ledger row retains its recorded accounting profile ID, which uses the
serve-time ID first and the recorded historical fallback second.
`configured_defaults` records a confirmed no-profile selection. A row in
that category has a null accounting profile ID. Groups with missing actor or
attribution identify the missing dimensions in `unknown_dimensions`.

Each ledger read returns the grouped counts and coverage totals from one
snapshot. Windows containing more than 50,000 matching ledger rows are
refused. The event aggregates keep their own limits and completeness flags.

Recall may return before the ledger writes or after a ledger write fails.
`coverage.committed_rows` reports the observed ledger numerator.
`coverage.returned_hit_coverage` is always `"unknown"` and
`coverage.returned_hit_count` is null in canonical results, including an
empty window. No denominator can be computed from the ledger.
