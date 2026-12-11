CREATE TABLE IF NOT EXISTS operation_proposals (
    proposal_id TEXT NOT NULL PRIMARY KEY CHECK (length(proposal_id) > 0),
    namespace TEXT NOT NULL CHECK (length(namespace) > 0),
    type_id TEXT NOT NULL CHECK (length(type_id) > 0),
    version INTEGER NOT NULL CHECK (typeof(version) = 'integer' AND version > 0),
    goal TEXT NOT NULL CHECK (length(goal) > 0),
    trace TEXT NOT NULL CHECK (length(trace) > 0),
    voided TEXT NOT NULL CHECK (voided IN ('keep', 'drop')),
    candidate_digest TEXT NOT NULL CHECK (length(candidate_digest) > 0),
    set_digest TEXT NOT NULL CHECK (length(set_digest) > 0),
    created_at_us INTEGER NOT NULL CHECK (created_at_us >= 0)
);

CREATE INDEX IF NOT EXISTS operation_proposals_same
    ON operation_proposals (namespace, type_id, goal, trace, voided, candidate_digest);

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
