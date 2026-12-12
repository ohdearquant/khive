-- Later proposal versions (ADR-222 A37.3), matching the SQLite table after its column
-- additions: a version 1 names the goal, trace and mode it was read from (A23.1); a later
-- version names the version it changes and that version's digest, and no goal, trace or mode.
-- The table's append-only triggers refuse row updates, not schema changes, so the existing rows
-- (all version 1, each with a goal, trace and mode) satisfy the new check as they stand.

ALTER TABLE {schema}.operation_proposals
    ADD COLUMN IF NOT EXISTS base_version BIGINT
        CHECK (base_version IS NULL OR base_version > 0),
    ADD COLUMN IF NOT EXISTS base_digest TEXT COLLATE "C"
        CHECK (base_digest IS NULL OR length(base_digest) > 0),
    ALTER COLUMN goal DROP NOT NULL,
    ALTER COLUMN trace DROP NOT NULL,
    ALTER COLUMN voided DROP NOT NULL;

ALTER TABLE {schema}.operation_proposals
    DROP CONSTRAINT IF EXISTS operation_proposals_version_shape;

ALTER TABLE {schema}.operation_proposals
    ADD CONSTRAINT operation_proposals_version_shape CHECK (
        (version = 1 AND base_version IS NULL AND base_digest IS NULL
            AND goal IS NOT NULL AND trace IS NOT NULL AND voided IS NOT NULL)
        OR (base_version IS NOT NULL AND version = base_version + 1 AND base_digest IS NOT NULL
            AND goal IS NULL AND trace IS NULL AND voided IS NULL));

CREATE INDEX IF NOT EXISTS operation_proposals_later
    ON {schema}.operation_proposals (namespace, type_id, base_version, candidate_digest);
