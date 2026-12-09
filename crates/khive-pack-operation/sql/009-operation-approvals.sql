CREATE TABLE IF NOT EXISTS operation_approvals (
    namespace TEXT NOT NULL CHECK (length(namespace) > 0),
    definition_id TEXT NOT NULL CHECK (length(definition_id) > 0),
    version INTEGER NOT NULL CHECK (typeof(version) = 'integer' AND version > 0),
    part TEXT NOT NULL CHECK (length(part) > 0),
    part_digest TEXT NOT NULL CHECK (length(part_digest) > 0),
    actor TEXT NOT NULL CHECK (length(actor) > 0),
    role TEXT NOT NULL CHECK (length(role) > 0),
    proposal_id TEXT CHECK (proposal_id IS NULL OR length(proposal_id) > 0),
    approved_at_us INTEGER NOT NULL CHECK (approved_at_us >= 0),
    PRIMARY KEY (namespace, definition_id, version, part, part_digest, actor, role)
);

CREATE INDEX IF NOT EXISTS operation_approvals_by_digest
    ON operation_approvals (namespace, definition_id, part_digest);

CREATE TRIGGER IF NOT EXISTS operation_approvals_no_replace
BEFORE INSERT ON operation_approvals
WHEN EXISTS (SELECT 1 FROM operation_approvals
    WHERE namespace = NEW.namespace AND definition_id = NEW.definition_id
        AND version = NEW.version AND part = NEW.part AND part_digest = NEW.part_digest
        AND actor = NEW.actor AND role = NEW.role)
BEGIN
    SELECT RAISE(ABORT, 'operation approvals are immutable');
END;

CREATE TRIGGER IF NOT EXISTS operation_approvals_no_update
BEFORE UPDATE ON operation_approvals
BEGIN
    SELECT RAISE(ABORT, 'operation approvals are immutable');
END;

CREATE TRIGGER IF NOT EXISTS operation_approvals_no_delete
BEFORE DELETE ON operation_approvals
BEGIN
    SELECT RAISE(ABORT, 'operation approvals are immutable');
END;
