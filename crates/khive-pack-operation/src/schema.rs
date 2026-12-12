//! Operation storage. Definitions, operations, records, the actors that recorded them, slot
//! decisions, source orders, the goal, word and approver lists, proposals and approvals are
//! append-only: every table refuses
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
    // The proposals of a version 1 read from trace groups (ADR-222 A23.1) and of later versions
    // (A37.3), each named by its kg proposal, kept to find the same change made again.
    include_str!("../sql/008-operation-proposals.sql"),
    // The approvals of contract parts (ADR-222 section 11, A15.7, A21), matched by part digest.
    include_str!("../sql/009-operation-approvals.sql"),
    // A namespace's approver list (ADR-222 A25.1), a table of its own because
    // `operation_namespace_lists` checks its list name against the goal and word lists.
    include_str!("../sql/010-operation-approver-lists.sql"),
    // The scoreboard rows operation.replay writes (ADR-222 A38.4), one per call.
    include_str!("../sql/011-operation-scoreboards.sql"),
];

/// Nullable columns added to an existing store's tables before the statements run. An operation
/// keeps the time the store wrote it in `recorded_at_us`, beside the `opened_at_us` the caller may
/// state; an operation an earlier build opened holds null there. A definition keeps its author in
/// `published_by`: the actor whose `define` call published it or, when an approval published it,
/// the proposal's proposer, with the proposal in `proposal_id` (ADR-222 A21.3, A23.1). A definition
/// an earlier build published holds null in both. A proposal keeps the version it changes in
/// `base_version` and that version's digest in `base_digest`, both null for a version 1 (ADR-222
/// A37.3). A definition keeps the time it takes effect from in `effective_from_us`, and an
/// operation keeps in `opened_unapproved` whether no approval stood behind the version it was
/// opened under and in `opened_as_of_us` the time at which `open` read the version in force, null
/// when the call named the version (ADR-222 A44.6); rows an earlier build wrote hold null in each,
/// and such a definition takes effect from its publication.
pub(crate) const OPERATION_COLUMN_ADDITIONS: &[khive_types::PackColumnAddition] = &[
    khive_types::PackColumnAddition {
        table: "operations",
        column: "recorded_at_us",
        affinity: khive_types::PackColumnAffinity::Integer,
    },
    khive_types::PackColumnAddition {
        table: "operation_definitions",
        column: "published_by",
        affinity: khive_types::PackColumnAffinity::Text,
    },
    khive_types::PackColumnAddition {
        table: "operation_definitions",
        column: "proposal_id",
        affinity: khive_types::PackColumnAffinity::Text,
    },
    khive_types::PackColumnAddition {
        table: "operation_proposals",
        column: "base_version",
        affinity: khive_types::PackColumnAffinity::Integer,
    },
    khive_types::PackColumnAddition {
        table: "operation_proposals",
        column: "base_digest",
        affinity: khive_types::PackColumnAffinity::Text,
    },
    khive_types::PackColumnAddition {
        table: "operation_definitions",
        column: "effective_from_us",
        affinity: khive_types::PackColumnAffinity::Integer,
    },
    khive_types::PackColumnAddition {
        table: "operations",
        column: "opened_unapproved",
        affinity: khive_types::PackColumnAffinity::Integer,
    },
    khive_types::PackColumnAddition {
        table: "operations",
        column: "opened_as_of_us",
        affinity: khive_types::PackColumnAffinity::Integer,
    },
];

/// The record kind check took `goal` after 0.25.0. A store created before that keeps the old
/// check in its stored `operation_records`, so the pack rebuilds that table, and
/// `operation_record_actors` whose rows reference it, once; the marker is the new kind's literal.
///
/// `operation_proposals` took later versions (ADR-222 A37.3). A store whose table was created for
/// version 1 proposals alone keeps goal, trace and mode required, so the pack rebuilds that table
/// once, after the column additions have given it `base_version` and `base_digest`. The marker is
/// a phrase of the new row-shape check: a column addition writes `base_digest` into the stored
/// statement itself, so the column's name cannot mark the new shape.
pub(crate) const OPERATION_TABLE_REPLACEMENTS: &[khive_types::PackTableReplacement] = &[
    khive_types::PackTableReplacement {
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
    },
    khive_types::PackTableReplacement {
        table: "operation_proposals",
        marker: "version = base_version + 1",
        columns: &[
            "proposal_id",
            "namespace",
            "type_id",
            "version",
            "goal",
            "trace",
            "voided",
            "candidate_digest",
            "set_digest",
            "created_at_us",
            "base_version",
            "base_digest",
        ],
        rebuilds: &["operation_proposals"],
        script: include_str!("../sql/replace-operation-proposals.sql"),
    },
];

/// Forward-only Postgres migrations for the operation pack's current schema end state
/// (ADR-228, R6, R7, R10). Each entry creates one logical table group with its primary keys,
/// constraints, indexes, and append-only trigger functions inside `{schema}`.
pub(crate) const OPERATION_POSTGRES_MIGRATIONS: &[khive_types::PackPostgresMigration] = &[
    khive_types::PackPostgresMigration {
        version: 1,
        name: "operation_definitions",
        text: include_str!("../sql/postgres/001-operation-definitions.pgsql"),
    },
    khive_types::PackPostgresMigration {
        version: 2,
        name: "operations_and_records",
        text: include_str!("../sql/postgres/002-operations-and-records.pgsql"),
    },
    khive_types::PackPostgresMigration {
        version: 3,
        name: "namespace_lists_and_decisions",
        text: include_str!("../sql/postgres/003-namespace-lists-and-decisions.pgsql"),
    },
    khive_types::PackPostgresMigration {
        version: 4,
        name: "proposals_approvals_scoreboards",
        text: include_str!("../sql/postgres/004-proposals-approvals-scoreboards.pgsql"),
    },
    khive_types::PackPostgresMigration {
        version: 5,
        name: "proposal_later_versions",
        text: include_str!("../sql/postgres/005-proposal-later-versions.pgsql"),
    },
    khive_types::PackPostgresMigration {
        version: 6,
        name: "version_in_force",
        text: include_str!("../sql/postgres/006-version-in-force.pgsql"),
    },
];
