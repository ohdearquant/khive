-- Rebuilds operation_proposals with the two row shapes of 008-operation-proposals.sql
-- (ADR-028 Amendment A7, ADR-222 A37.3): goal, trace and voided are null for a later version. The
-- pack's column additions have already given the stored table base_version and base_digest, so
-- the table keeps its columns and every row. It is created under another name exactly as its own
-- statement creates it, filled, and renamed into place. The pack's schema plan then recreates the
-- triggers and the indexes that went with the old table.
CREATE TABLE operation_proposals_replacement (
    proposal_id TEXT NOT NULL PRIMARY KEY CHECK (length(proposal_id) > 0),
    namespace TEXT NOT NULL CHECK (length(namespace) > 0),
    type_id TEXT NOT NULL CHECK (length(type_id) > 0),
    version INTEGER NOT NULL CHECK (typeof(version) = 'integer' AND version > 0),
    goal TEXT CHECK (goal IS NULL OR length(goal) > 0),
    trace TEXT CHECK (trace IS NULL OR length(trace) > 0),
    voided TEXT CHECK (voided IS NULL OR voided IN ('keep', 'drop')),
    candidate_digest TEXT NOT NULL CHECK (length(candidate_digest) > 0),
    set_digest TEXT NOT NULL CHECK (length(set_digest) > 0),
    created_at_us INTEGER NOT NULL CHECK (created_at_us >= 0),
    base_version INTEGER CHECK (base_version IS NULL OR
        (typeof(base_version) = 'integer' AND base_version > 0)),
    base_digest TEXT CHECK (base_digest IS NULL OR length(base_digest) > 0),
    -- A version 1 names the goal, trace and mode it was read from (ADR-222 A23.1); a later
    -- version names the version it changes and that version's digest, and no goal, trace or
    -- mode (A37.3).
    CHECK ((version = 1 AND base_version IS NULL AND base_digest IS NULL
            AND goal IS NOT NULL AND trace IS NOT NULL AND voided IS NOT NULL)
        OR (base_version IS NOT NULL AND version = base_version + 1 AND base_digest IS NOT NULL
            AND goal IS NULL AND trace IS NULL AND voided IS NULL))
);

INSERT INTO operation_proposals_replacement (proposal_id, namespace, type_id, version, goal,
    trace, voided, candidate_digest, set_digest, created_at_us, base_version, base_digest)
SELECT proposal_id, namespace, type_id, version, goal, trace, voided, candidate_digest,
    set_digest, created_at_us, base_version, base_digest
FROM operation_proposals
ORDER BY proposal_id;

DROP TABLE operation_proposals;
ALTER TABLE operation_proposals_replacement RENAME TO operation_proposals;
