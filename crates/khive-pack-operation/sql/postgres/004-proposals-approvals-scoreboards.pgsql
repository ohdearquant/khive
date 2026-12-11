-- Trace proposals, contract-part approvals, and replay scoreboards.
-- Every table is append-only and refuses replacement, update, deletion, and
-- truncation by trigger.

CREATE TABLE IF NOT EXISTS {schema}.operation_proposals (
    proposal_id      TEXT COLLATE "C" NOT NULL PRIMARY KEY CHECK (length(proposal_id) > 0),
    namespace        TEXT COLLATE "C" NOT NULL CHECK (length(namespace) > 0),
    type_id          TEXT COLLATE "C" NOT NULL CHECK (length(type_id) > 0),
    version          BIGINT NOT NULL CHECK (version > 0),
    goal             TEXT COLLATE "C" NOT NULL CHECK (length(goal) > 0),
    trace            TEXT COLLATE "C" NOT NULL CHECK (length(trace) > 0),
    voided           TEXT COLLATE "C" NOT NULL CHECK (voided IN ('keep', 'drop')),
    candidate_digest TEXT COLLATE "C" NOT NULL CHECK (length(candidate_digest) > 0),
    set_digest       TEXT COLLATE "C" NOT NULL CHECK (length(set_digest) > 0),
    created_at_us    BIGINT NOT NULL CHECK (created_at_us >= 0)
);

CREATE INDEX IF NOT EXISTS operation_proposals_same
    ON {schema}.operation_proposals (namespace, type_id, goal, trace, voided, candidate_digest);

CREATE OR REPLACE FUNCTION {schema}.operation_proposals_no_replace() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM {schema}.operation_proposals
        WHERE proposal_id = NEW.proposal_id
    ) THEN
        RAISE EXCEPTION 'operation proposals are immutable';
    END IF;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE TRIGGER operation_proposals_no_replace
BEFORE INSERT ON {schema}.operation_proposals
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_proposals_no_replace();

CREATE OR REPLACE TRIGGER operation_proposals_no_update
BEFORE UPDATE ON {schema}.operation_proposals
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_refuse_mutation('operation proposals are immutable');

CREATE OR REPLACE TRIGGER operation_proposals_no_delete
BEFORE DELETE ON {schema}.operation_proposals
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_refuse_mutation('operation proposals are immutable');

CREATE OR REPLACE TRIGGER operation_proposals_no_truncate
BEFORE TRUNCATE ON {schema}.operation_proposals
FOR EACH STATEMENT EXECUTE FUNCTION {schema}.operation_refuse_mutation('operation_proposals is immutable and cannot be truncated');

CREATE TABLE IF NOT EXISTS {schema}.operation_approvals (
    namespace      TEXT COLLATE "C" NOT NULL CHECK (length(namespace) > 0),
    definition_id  TEXT COLLATE "C" NOT NULL CHECK (length(definition_id) > 0),
    version        BIGINT NOT NULL CHECK (version > 0),
    part           TEXT COLLATE "C" NOT NULL CHECK (length(part) > 0),
    part_digest    TEXT COLLATE "C" NOT NULL CHECK (length(part_digest) > 0),
    actor          TEXT COLLATE "C" NOT NULL CHECK (length(actor) > 0),
    role           TEXT COLLATE "C" NOT NULL CHECK (length(role) > 0),
    proposal_id    TEXT COLLATE "C" CHECK (proposal_id IS NULL OR length(proposal_id) > 0),
    approved_at_us BIGINT NOT NULL CHECK (approved_at_us >= 0),
    PRIMARY KEY (namespace, definition_id, version, part, part_digest, actor, role)
);

CREATE INDEX IF NOT EXISTS operation_approvals_by_digest
    ON {schema}.operation_approvals (namespace, definition_id, part_digest);

CREATE OR REPLACE FUNCTION {schema}.operation_approvals_no_replace() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM {schema}.operation_approvals
        WHERE namespace = NEW.namespace
          AND definition_id = NEW.definition_id
          AND version = NEW.version
          AND part = NEW.part
          AND part_digest = NEW.part_digest
          AND actor = NEW.actor
          AND role = NEW.role
    ) THEN
        RAISE EXCEPTION 'operation approvals are immutable';
    END IF;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE TRIGGER operation_approvals_no_replace
BEFORE INSERT ON {schema}.operation_approvals
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_approvals_no_replace();

CREATE OR REPLACE TRIGGER operation_approvals_no_update
BEFORE UPDATE ON {schema}.operation_approvals
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_refuse_mutation('operation approvals are immutable');

CREATE OR REPLACE TRIGGER operation_approvals_no_delete
BEFORE DELETE ON {schema}.operation_approvals
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_refuse_mutation('operation approvals are immutable');

CREATE OR REPLACE TRIGGER operation_approvals_no_truncate
BEFORE TRUNCATE ON {schema}.operation_approvals
FOR EACH STATEMENT EXECUTE FUNCTION {schema}.operation_refuse_mutation('operation_approvals is immutable and cannot be truncated');

CREATE TABLE IF NOT EXISTS {schema}.operation_scoreboards (
    scoreboard_id     TEXT COLLATE "C" PRIMARY KEY NOT NULL CHECK (length(scoreboard_id) > 0),
    namespace         TEXT COLLATE "C" NOT NULL CHECK (length(namespace) > 0),
    definition_id     TEXT COLLATE "C" NOT NULL CHECK (length(definition_id) > 0),
    version           BIGINT NOT NULL CHECK (version > 0),
    definition_digest TEXT COLLATE "C" NOT NULL CHECK (length(definition_digest) > 0),
    label             TEXT COLLATE "C" NOT NULL CHECK (length(label) > 0),
    population_digest TEXT COLLATE "C" NOT NULL CHECK (length(population_digest) > 0),
    counts            TEXT NOT NULL CHECK (length(counts) > 0),
    counts_digest     TEXT COLLATE "C" NOT NULL CHECK (length(counts_digest) > 0),
    observed_at_us    BIGINT NOT NULL CHECK (observed_at_us >= 0),
    recorded_by       TEXT COLLATE "C" NOT NULL CHECK (length(recorded_by) > 0)
);

CREATE INDEX IF NOT EXISTS operation_scoreboards_by_type
    ON {schema}.operation_scoreboards (namespace, definition_id, version);

CREATE OR REPLACE FUNCTION {schema}.operation_scoreboards_no_replace() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM {schema}.operation_scoreboards
        WHERE scoreboard_id = NEW.scoreboard_id
    ) THEN
        RAISE EXCEPTION 'operation scoreboards are immutable';
    END IF;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE TRIGGER operation_scoreboards_no_replace
BEFORE INSERT ON {schema}.operation_scoreboards
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_scoreboards_no_replace();

CREATE OR REPLACE TRIGGER operation_scoreboards_no_update
BEFORE UPDATE ON {schema}.operation_scoreboards
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_refuse_mutation('operation scoreboards are immutable');

CREATE OR REPLACE TRIGGER operation_scoreboards_no_delete
BEFORE DELETE ON {schema}.operation_scoreboards
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_refuse_mutation('operation scoreboards are immutable');

CREATE OR REPLACE TRIGGER operation_scoreboards_no_truncate
BEFORE TRUNCATE ON {schema}.operation_scoreboards
FOR EACH STATEMENT EXECUTE FUNCTION {schema}.operation_refuse_mutation('operation_scoreboards is immutable and cannot be truncated');
