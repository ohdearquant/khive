//! Operation storage. Definitions, operations, records, the actors that recorded them, slot
//! decisions, source orders and the goal and word lists are append-only: every table refuses
//! an update, a delete and an insert over an existing key, so a pinned definition and a recorded
//! fact read the same forever. An operation never lives in the namespace that holds its type.

/// One entry per table. Each entry opens with its table's `CREATE TABLE` and carries that
/// table's triggers: the pack-schema collision check reads the table name from the first
/// statement of an entry.
///
/// Every entry is applied with `CREATE ... IF NOT EXISTS` at each start and is never versioned,
/// so a table's checks are fixed once a store has created it, and a column it gains later is a
/// nullable one declared in [`OPERATION_COLUMN_ADDITIONS`]. A new kind of record
/// gets a table of its own: the source order is kept beside the definitions, not as a third
/// definition kind, because a store that already holds `operation_definitions` keeps its `kind`
/// check (ADR-222 A2.6). A check that must change on an existing store changes through a
/// declared rebuild in [`OPERATION_TABLE_REPLACEMENTS`] (ADR-028 Amendment A7).
pub(crate) const OPERATION_SCHEMA_STATEMENTS: &[&str] = &[
    include_str!("../sql/001-operation-definitions.sql"),
    include_str!("../sql/002-operations.sql"),
    include_str!("../sql/003-operation-records.sql"),
    include_str!("../sql/004-operation-slot-decisions.sql"),
    include_str!("../sql/005-operation-source-orders.sql"),
    // The actor that wrote each record (ADR-222 A11.1). It is a table of its own because
    // `operation_records` keeps the columns it was created with.
    include_str!("../sql/006-operation-record-actors.sql"),
    // A namespace's goal list and word list (ADR-222 A15.2), each versioned as a source order
    // is, kept in one table told apart by `list`.
    include_str!("../sql/007-operation-namespace-lists.sql"),
    // The version 1 proposals made from trace groups (ADR-222 A23.1), each named by its kg
    // proposal, kept to find the same change made again.
    include_str!("../sql/008-operation-proposals.sql"),
];

/// Nullable columns added to an existing store's tables before the statements run. An operation
/// keeps the time the store wrote it in `recorded_at_us`, beside the `opened_at_us` the caller may
/// state; an operation an earlier build opened holds null there.
pub(crate) const OPERATION_COLUMN_ADDITIONS: &[khive_types::PackColumnAddition] =
    &[khive_types::PackColumnAddition {
        table: "operations",
        column: "recorded_at_us",
        affinity: khive_types::PackColumnAffinity::Integer,
    }];

/// The record kind check took `goal` after 0.25.0. A store created before that keeps the old
/// check in its stored `operation_records`, so the pack rebuilds that table, and
/// `operation_record_actors` whose rows reference it, once; the marker is the new kind's literal.
pub(crate) const OPERATION_TABLE_REPLACEMENTS: &[khive_types::PackTableReplacement] =
    &[khive_types::PackTableReplacement {
        table: "operation_records",
        marker: "'goal'",
        columns: &[
            "operation_id",
            "sequence",
            "namespace",
            "kind",
            "caller_key",
            "payload_digest",
            "payload_bytes",
            "observed_at_us",
            "recorded_at_us",
            "supersedes_sequence",
        ],
        rebuilds: &["operation_records", "operation_record_actors"],
        script: include_str!("../sql/replace-operation-records.sql"),
    }];
