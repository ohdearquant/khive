-- The version in force (ADR-222 A44.6), matching the SQLite tables after their column
-- additions: a definition keeps the time it takes effect from, and an operation keeps whether it
-- was opened under a version that no approval stood behind and the time at which open read the
-- version in force. Each is null on rows an earlier build wrote. The tables' append-only
-- triggers refuse row updates, not schema changes.

ALTER TABLE {schema}.operation_definitions
    ADD COLUMN IF NOT EXISTS effective_from_us BIGINT
        CHECK (effective_from_us IS NULL OR effective_from_us >= 0);

ALTER TABLE {schema}.operations
    ADD COLUMN IF NOT EXISTS opened_unapproved BIGINT
        CHECK (opened_unapproved IS NULL OR opened_unapproved IN (0, 1));

ALTER TABLE {schema}.operations
    ADD COLUMN IF NOT EXISTS opened_as_of_us BIGINT
        CHECK (opened_as_of_us IS NULL OR opened_as_of_us >= 0);
