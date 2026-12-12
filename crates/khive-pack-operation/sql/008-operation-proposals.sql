CREATE TABLE IF NOT EXISTS operation_proposals (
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

CREATE INDEX IF NOT EXISTS operation_proposals_same
    ON operation_proposals (namespace, type_id, goal, trace, voided, candidate_digest);

CREATE INDEX IF NOT EXISTS operation_proposals_later
    ON operation_proposals (namespace, type_id, base_version, candidate_digest);

CREATE TRIGGER IF NOT EXISTS operation_proposals_no_replace
BEFORE INSERT ON operation_proposals
WHEN EXISTS (SELECT 1 FROM operation_proposals WHERE proposal_id = NEW.proposal_id)
BEGIN
    SELECT RAISE(ABORT, 'operation proposals are immutable');
END;

CREATE TRIGGER IF NOT EXISTS operation_proposals_no_update
BEFORE UPDATE ON operation_proposals
BEGIN
    SELECT RAISE(ABORT, 'operation proposals are immutable');
END;

CREATE TRIGGER IF NOT EXISTS operation_proposals_no_delete
BEFORE DELETE ON operation_proposals
BEGIN
    SELECT RAISE(ABORT, 'operation proposals are immutable');
END;
