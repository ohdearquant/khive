-- Charter subjects, runs, phases, evidence, attempts and commands in Postgres
-- form (ADR-228).
--
-- Tables participating in circular deferrable foreign keys (subjects, runs,
-- phases, attempts) are created first with acyclic foreign keys; the
-- back-referencing deferrable foreign keys are added immediately after.

CREATE TABLE IF NOT EXISTS {schema}.charter_subjects (
    policy_domain        TEXT COLLATE "C" NOT NULL CHECK (pg_catalog.length(policy_domain) > 0),
    subject_id           TEXT COLLATE "C" NOT NULL CHECK (pg_catalog.length(subject_id) > 0),
    namespace            TEXT COLLATE "C" NOT NULL,
    subject_kind         TEXT COLLATE "C",
    subject_ref          TEXT COLLATE "C",
    forge                TEXT COLLATE "C",
    repository_id        TEXT COLLATE "C",
    pull_request_id      TEXT COLLATE "C",
    target               TEXT COLLATE "C",
    revision             BIGINT NOT NULL DEFAULT 0 CHECK (revision >= 0),
    subject_epoch        BIGINT NOT NULL DEFAULT 0 CHECK (subject_epoch >= 0),
    candidate_digest     TEXT COLLATE "C" NOT NULL CHECK (pg_catalog.length(candidate_digest) > 0),
    candidate_bytes      BYTEA NOT NULL,
    eligible_run_id      TEXT COLLATE "C",
    in_flight_attempt_id TEXT COLLATE "C",
    created_at_us        BIGINT NOT NULL CHECK (created_at_us >= 0),
    updated_at_us        BIGINT NOT NULL CHECK (updated_at_us >= created_at_us),
    PRIMARY KEY (subject_id),
    CHECK (
        subject_kind IS NOT NULL AND pg_catalog.length(subject_kind) > 0
        AND subject_ref IS NOT NULL AND pg_catalog.length(subject_ref) > 0
    )
);

CREATE UNIQUE INDEX IF NOT EXISTS charter_subjects_kind_ref_unique
    ON {schema}.charter_subjects (subject_kind, subject_ref);

CREATE OR REPLACE FUNCTION {schema}.charter_subjects_identity_immutable() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.subject_id IS DISTINCT FROM OLD.subject_id
        OR NEW.subject_kind IS DISTINCT FROM OLD.subject_kind
        OR NEW.subject_ref IS DISTINCT FROM OLD.subject_ref
        OR NEW.policy_domain IS DISTINCT FROM OLD.policy_domain
        OR NEW.namespace IS DISTINCT FROM OLD.namespace
        OR NEW.created_at_us IS DISTINCT FROM OLD.created_at_us
    THEN
        RAISE EXCEPTION 'charter subject identity is immutable';
    END IF;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE TRIGGER charter_subjects_identity_immutable
BEFORE UPDATE ON {schema}.charter_subjects
FOR EACH ROW EXECUTE FUNCTION {schema}.charter_subjects_identity_immutable();

CREATE OR REPLACE FUNCTION {schema}.charter_subjects_no_delete() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'charter subject identity is immutable';
END;
$$;

CREATE OR REPLACE TRIGGER charter_subjects_no_delete
BEFORE DELETE ON {schema}.charter_subjects
FOR EACH ROW EXECUTE FUNCTION {schema}.charter_subjects_no_delete();

CREATE OR REPLACE FUNCTION {schema}.charter_subjects_no_truncate() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'charter_subjects identity is immutable and cannot be truncated';
END;
$$;

CREATE OR REPLACE TRIGGER charter_subjects_no_truncate
BEFORE TRUNCATE ON {schema}.charter_subjects
FOR EACH STATEMENT EXECUTE FUNCTION {schema}.charter_subjects_no_truncate();

CREATE TABLE IF NOT EXISTS {schema}.charter_runs (
    policy_domain      TEXT COLLATE "C" NOT NULL,
    run_id             TEXT COLLATE "C" NOT NULL CHECK (pg_catalog.length(run_id) > 0),
    namespace          TEXT COLLATE "C" NOT NULL,
    run_key            TEXT COLLATE "C" NOT NULL UNIQUE CHECK (pg_catalog.length(run_key) > 0),
    subject_id         TEXT COLLATE "C" NOT NULL,
    subject_epoch      BIGINT NOT NULL CHECK (subject_epoch >= 0),
    charter_id         TEXT COLLATE "C" NOT NULL,
    definition_version BIGINT NOT NULL,
    definition_digest  TEXT COLLATE "C" NOT NULL,
    candidate_digest   TEXT COLLATE "C" NOT NULL CHECK (pg_catalog.length(candidate_digest) > 0),
    candidate_bytes    BYTEA NOT NULL,
    assurance          TEXT COLLATE "C" NOT NULL DEFAULT 'recording_only' CHECK (assurance = 'recording_only'),
    state              TEXT COLLATE "C" NOT NULL CHECK (state IN ('open', 'completed', 'cancelled', 'superseded', 'invalidated', 'failed')),
    parent_run_id      TEXT COLLATE "C",
    terminal_outcome   TEXT COLLATE "C",
    current_phase_id   TEXT COLLATE "C",
    revision           BIGINT NOT NULL DEFAULT 0 CHECK (revision >= 0),
    created_at_us      BIGINT NOT NULL CHECK (created_at_us >= 0),
    updated_at_us      BIGINT NOT NULL CHECK (updated_at_us >= created_at_us),
    PRIMARY KEY (policy_domain, run_id),
    UNIQUE (run_id),
    UNIQUE (subject_id, run_id),
    UNIQUE (policy_domain, subject_id, run_id),
    CHECK (parent_run_id IS NULL OR parent_run_id <> run_id),
    FOREIGN KEY (subject_id)
        REFERENCES {schema}.charter_subjects (subject_id),
    FOREIGN KEY (policy_domain, charter_id, definition_version, definition_digest)
        REFERENCES {schema}.charter_definitions (policy_domain, charter_id, version, definition_digest),
    FOREIGN KEY (policy_domain, parent_run_id)
        REFERENCES {schema}.charter_runs (policy_domain, run_id)
);

CREATE OR REPLACE FUNCTION {schema}.charter_runs_pins_immutable() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.policy_domain IS DISTINCT FROM OLD.policy_domain
        OR NEW.run_id IS DISTINCT FROM OLD.run_id
        OR NEW.namespace IS DISTINCT FROM OLD.namespace
        OR NEW.run_key IS DISTINCT FROM OLD.run_key
        OR NEW.subject_id IS DISTINCT FROM OLD.subject_id
        OR NEW.subject_epoch IS DISTINCT FROM OLD.subject_epoch
        OR NEW.charter_id IS DISTINCT FROM OLD.charter_id
        OR NEW.definition_version IS DISTINCT FROM OLD.definition_version
        OR NEW.definition_digest IS DISTINCT FROM OLD.definition_digest
        OR NEW.candidate_digest IS DISTINCT FROM OLD.candidate_digest
        OR NEW.candidate_bytes IS DISTINCT FROM OLD.candidate_bytes
        OR NEW.assurance IS DISTINCT FROM OLD.assurance
        OR NEW.parent_run_id IS DISTINCT FROM OLD.parent_run_id
        OR NEW.created_at_us IS DISTINCT FROM OLD.created_at_us
    THEN
        RAISE EXCEPTION 'charter run pins are immutable';
    END IF;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE TRIGGER charter_runs_pins_immutable
BEFORE UPDATE ON {schema}.charter_runs
FOR EACH ROW EXECUTE FUNCTION {schema}.charter_runs_pins_immutable();

CREATE OR REPLACE FUNCTION {schema}.charter_runs_no_delete() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'charter run identity is immutable';
END;
$$;

CREATE OR REPLACE TRIGGER charter_runs_no_delete
BEFORE DELETE ON {schema}.charter_runs
FOR EACH ROW EXECUTE FUNCTION {schema}.charter_runs_no_delete();

CREATE OR REPLACE FUNCTION {schema}.charter_runs_no_truncate() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'charter_runs identity is immutable and cannot be truncated';
END;
$$;

CREATE OR REPLACE TRIGGER charter_runs_no_truncate
BEFORE TRUNCATE ON {schema}.charter_runs
FOR EACH STATEMENT EXECUTE FUNCTION {schema}.charter_runs_no_truncate();

CREATE TABLE IF NOT EXISTS {schema}.charter_phases (
    policy_domain    TEXT COLLATE "C" NOT NULL,
    run_id           TEXT COLLATE "C" NOT NULL,
    phase_id         TEXT COLLATE "C" NOT NULL CHECK (pg_catalog.length(phase_id) > 0),
    namespace        TEXT COLLATE "C" NOT NULL,
    ordinal          BIGINT NOT NULL CHECK (ordinal > 0),
    state            TEXT COLLATE "C" NOT NULL CHECK (state IN ('dormant', 'waiting_trigger', 'waiting_gate', 'waiting_actor', 'ready', 'executing', 'uncertain', 'completed')),
    assignee_kind    TEXT COLLATE "C" NOT NULL CHECK (assignee_kind IN ('actor', 'role')),
    assignee         TEXT COLLATE "C" NOT NULL CHECK (pg_catalog.length(assignee) > 0),
    round            BIGINT CHECK (round IS NOT NULL AND round >= 0),
    entered_sequence BIGINT,
    waiting_on       TEXT,
    revision         BIGINT NOT NULL DEFAULT 0 CHECK (revision >= 0),
    created_at_us    BIGINT NOT NULL CHECK (created_at_us >= 0),
    updated_at_us    BIGINT NOT NULL CHECK (updated_at_us >= created_at_us),
    PRIMARY KEY (policy_domain, run_id, phase_id),
    UNIQUE (policy_domain, run_id, ordinal),
    FOREIGN KEY (policy_domain, run_id)
        REFERENCES {schema}.charter_runs (policy_domain, run_id)
);

CREATE TABLE IF NOT EXISTS {schema}.charter_evidence (
    policy_domain       TEXT COLLATE "C" NOT NULL,
    run_id              TEXT COLLATE "C" NOT NULL,
    sequence            BIGINT NOT NULL CHECK (sequence > 0),
    namespace           TEXT COLLATE "C" NOT NULL,
    kind                TEXT COLLATE "C" NOT NULL CHECK (pg_catalog.length(kind) > 0),
    producer            TEXT COLLATE "C" NOT NULL CHECK (pg_catalog.length(producer) > 0),
    source_identity     TEXT COLLATE "C" NOT NULL CHECK (pg_catalog.length(source_identity) > 0),
    source_event_id     TEXT COLLATE "C" NOT NULL CHECK (pg_catalog.length(source_event_id) > 0),
    observed_from_us    BIGINT,
    observed_until_us   BIGINT,
    completeness        TEXT COLLATE "C" CHECK (completeness IN ('complete', 'partial', 'unavailable')),
    payload_digest      TEXT COLLATE "C" NOT NULL CHECK (pg_catalog.length(payload_digest) > 0),
    payload_bytes       BYTEA NOT NULL,
    supersedes_sequence BIGINT CHECK (supersedes_sequence > 0 AND supersedes_sequence < sequence),
    received_at_us      BIGINT NOT NULL CHECK (received_at_us >= 0),
    PRIMARY KEY (policy_domain, run_id, sequence),
    UNIQUE (policy_domain, run_id, producer, kind, source_identity, source_event_id),
    CHECK (
        (observed_from_us IS NULL AND observed_until_us IS NULL)
        OR (
            observed_from_us IS NOT NULL
            AND observed_until_us IS NOT NULL
            AND observed_from_us >= 0
            AND observed_until_us >= observed_from_us
        )
    ),
    FOREIGN KEY (policy_domain, run_id)
        REFERENCES {schema}.charter_runs (policy_domain, run_id),
    FOREIGN KEY (policy_domain, run_id, supersedes_sequence)
        REFERENCES {schema}.charter_evidence (policy_domain, run_id, sequence)
);

-- ADR-228 (Concurrent writers, R6): "an operation's next record takes a row
-- lock on that operation and a unique constraint on its sequence". Locking the
-- parent run row FOR NO KEY UPDATE serializes concurrent evidence appends for
-- that run under READ COMMITTED without blocking foreign-key FOR KEY SHARE
-- checks from child tables, and PRIMARY KEY (policy_domain, run_id, sequence)
-- enforces sequence uniqueness.
CREATE OR REPLACE FUNCTION {schema}.charter_evidence_dense_sequence() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    expected_sequence BIGINT;
BEGIN
    PERFORM 1
    FROM {schema}.charter_runs
    WHERE policy_domain = NEW.policy_domain
      AND run_id = NEW.run_id
    FOR NO KEY UPDATE;

    SELECT COALESCE(pg_catalog.max(sequence), 0) + 1
    INTO expected_sequence
    FROM {schema}.charter_evidence
    WHERE policy_domain = NEW.policy_domain
      AND run_id = NEW.run_id;

    IF NEW.sequence IS DISTINCT FROM expected_sequence THEN
        RAISE EXCEPTION 'charter evidence sequence must be dense';
    END IF;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE TRIGGER charter_evidence_dense_sequence
BEFORE INSERT ON {schema}.charter_evidence
FOR EACH ROW EXECUTE FUNCTION {schema}.charter_evidence_dense_sequence();

CREATE OR REPLACE FUNCTION {schema}.charter_evidence_immutable() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'charter evidence is immutable';
END;
$$;

CREATE OR REPLACE TRIGGER charter_evidence_no_update
BEFORE UPDATE ON {schema}.charter_evidence
FOR EACH ROW EXECUTE FUNCTION {schema}.charter_evidence_immutable();

CREATE OR REPLACE TRIGGER charter_evidence_no_delete
BEFORE DELETE ON {schema}.charter_evidence
FOR EACH ROW EXECUTE FUNCTION {schema}.charter_evidence_immutable();

CREATE OR REPLACE FUNCTION {schema}.charter_evidence_no_truncate() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'charter_evidence is immutable and cannot be truncated';
END;
$$;

CREATE OR REPLACE TRIGGER charter_evidence_no_truncate
BEFORE TRUNCATE ON {schema}.charter_evidence
FOR EACH STATEMENT EXECUTE FUNCTION {schema}.charter_evidence_no_truncate();

CREATE TABLE IF NOT EXISTS {schema}.charter_attempts (
    policy_domain               TEXT COLLATE "C" NOT NULL,
    attempt_id                  TEXT COLLATE "C" NOT NULL CHECK (pg_catalog.length(attempt_id) > 0),
    namespace                   TEXT COLLATE "C" NOT NULL,
    subject_id                  TEXT COLLATE "C" NOT NULL,
    run_id                      TEXT COLLATE "C" NOT NULL,
    phase_id                    TEXT COLLATE "C" NOT NULL,
    state                       TEXT COLLATE "C" NOT NULL CHECK (state IN ('claimed', 'dispatching', 'uncertain', 'resolved')),
    descriptor_digest           TEXT COLLATE "C" NOT NULL CHECK (pg_catalog.length(descriptor_digest) > 0),
    descriptor_bytes            BYTEA NOT NULL,
    evaluation_sequence         BIGINT NOT NULL,
    grant_consumption_reference TEXT COLLATE "C",
    executor                    TEXT COLLATE "C" NOT NULL CHECK (pg_catalog.length(executor) > 0),
    deadline_at_us              BIGINT NOT NULL CHECK (deadline_at_us >= 0),
    git_receipt_reference       TEXT COLLATE "C",
    outcome_bytes               BYTEA,
    revision                    BIGINT NOT NULL DEFAULT 0 CHECK (revision >= 0),
    created_at_us               BIGINT NOT NULL CHECK (created_at_us >= 0),
    resolved_at_us              BIGINT,
    PRIMARY KEY (policy_domain, attempt_id),
    UNIQUE (attempt_id),
    UNIQUE (subject_id, attempt_id),
    CHECK (
        (
            state = 'resolved'
            AND outcome_bytes IS NOT NULL
            AND resolved_at_us IS NOT NULL
            AND resolved_at_us >= created_at_us
        )
        OR (
            state <> 'resolved'
            AND outcome_bytes IS NULL
            AND resolved_at_us IS NULL
        )
    ),
    FOREIGN KEY (policy_domain, subject_id, run_id)
        REFERENCES {schema}.charter_runs (policy_domain, subject_id, run_id),
    FOREIGN KEY (policy_domain, run_id, phase_id)
        REFERENCES {schema}.charter_phases (policy_domain, run_id, phase_id),
    FOREIGN KEY (policy_domain, run_id, evaluation_sequence)
        REFERENCES {schema}.charter_evidence (policy_domain, run_id, sequence)
);

CREATE UNIQUE INDEX IF NOT EXISTS charter_attempts_one_unresolved_subject
    ON {schema}.charter_attempts (subject_id)
    WHERE state IN ('claimed', 'dispatching', 'uncertain');

CREATE OR REPLACE FUNCTION {schema}.charter_attempts_pins_immutable() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.policy_domain IS DISTINCT FROM OLD.policy_domain
        OR NEW.attempt_id IS DISTINCT FROM OLD.attempt_id
        OR NEW.namespace IS DISTINCT FROM OLD.namespace
        OR NEW.subject_id IS DISTINCT FROM OLD.subject_id
        OR NEW.run_id IS DISTINCT FROM OLD.run_id
        OR NEW.phase_id IS DISTINCT FROM OLD.phase_id
        OR NEW.descriptor_digest IS DISTINCT FROM OLD.descriptor_digest
        OR NEW.descriptor_bytes IS DISTINCT FROM OLD.descriptor_bytes
        OR NEW.evaluation_sequence IS DISTINCT FROM OLD.evaluation_sequence
        OR NEW.grant_consumption_reference IS DISTINCT FROM OLD.grant_consumption_reference
        OR NEW.executor IS DISTINCT FROM OLD.executor
        OR NEW.deadline_at_us IS DISTINCT FROM OLD.deadline_at_us
        OR NEW.created_at_us IS DISTINCT FROM OLD.created_at_us
    THEN
        RAISE EXCEPTION 'charter attempt pins are immutable';
    END IF;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE TRIGGER charter_attempts_pins_immutable
BEFORE UPDATE ON {schema}.charter_attempts
FOR EACH ROW EXECUTE FUNCTION {schema}.charter_attempts_pins_immutable();

CREATE OR REPLACE FUNCTION {schema}.charter_attempts_no_delete() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'charter attempt history is immutable';
END;
$$;

CREATE OR REPLACE TRIGGER charter_attempts_no_delete
BEFORE DELETE ON {schema}.charter_attempts
FOR EACH ROW EXECUTE FUNCTION {schema}.charter_attempts_no_delete();

CREATE OR REPLACE FUNCTION {schema}.charter_attempts_no_truncate() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'charter_attempts history is immutable and cannot be truncated';
END;
$$;

CREATE OR REPLACE TRIGGER charter_attempts_no_truncate
BEFORE TRUNCATE ON {schema}.charter_attempts
FOR EACH STATEMENT EXECUTE FUNCTION {schema}.charter_attempts_no_truncate();

-- Back-referencing deferrable foreign keys across subjects, runs, phases and attempts.
ALTER TABLE {schema}.charter_runs
    ADD CONSTRAINT charter_runs_current_phase_fkey
    FOREIGN KEY (policy_domain, run_id, current_phase_id)
    REFERENCES {schema}.charter_phases (policy_domain, run_id, phase_id)
    DEFERRABLE INITIALLY DEFERRED;

ALTER TABLE {schema}.charter_subjects
    ADD CONSTRAINT charter_subjects_eligible_run_fkey
    FOREIGN KEY (subject_id, eligible_run_id)
    REFERENCES {schema}.charter_runs (subject_id, run_id)
    DEFERRABLE INITIALLY DEFERRED;

ALTER TABLE {schema}.charter_subjects
    ADD CONSTRAINT charter_subjects_in_flight_attempt_fkey
    FOREIGN KEY (subject_id, in_flight_attempt_id)
    REFERENCES {schema}.charter_attempts (subject_id, attempt_id)
    DEFERRABLE INITIALLY DEFERRED;

CREATE TABLE IF NOT EXISTS {schema}.charter_commands (
    policy_domain  TEXT COLLATE "C" NOT NULL CHECK (pg_catalog.length(policy_domain) > 0),
    caller         TEXT COLLATE "C" NOT NULL CHECK (pg_catalog.length(caller) > 0),
    request_id     TEXT COLLATE "C" NOT NULL CHECK (pg_catalog.length(request_id) > 0),
    namespace      TEXT COLLATE "C" NOT NULL,
    verb           TEXT COLLATE "C" NOT NULL CHECK (pg_catalog.length(verb) > 0),
    request_digest TEXT COLLATE "C" NOT NULL CHECK (pg_catalog.length(request_digest) > 0),
    disposition    TEXT COLLATE "C" NOT NULL CHECK (pg_catalog.length(disposition) > 0),
    result_bytes   BYTEA NOT NULL,
    run_id         TEXT COLLATE "C",
    created_at_us  BIGINT NOT NULL CHECK (created_at_us >= 0),
    PRIMARY KEY (caller, request_id),
    FOREIGN KEY (policy_domain, run_id)
        REFERENCES {schema}.charter_runs (policy_domain, run_id)
);

CREATE OR REPLACE FUNCTION {schema}.charter_commands_immutable() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'charter command receipts are immutable';
END;
$$;

CREATE OR REPLACE TRIGGER charter_commands_no_update
BEFORE UPDATE ON {schema}.charter_commands
FOR EACH ROW EXECUTE FUNCTION {schema}.charter_commands_immutable();

CREATE OR REPLACE TRIGGER charter_commands_no_delete
BEFORE DELETE ON {schema}.charter_commands
FOR EACH ROW EXECUTE FUNCTION {schema}.charter_commands_immutable();

CREATE OR REPLACE FUNCTION {schema}.charter_commands_no_truncate() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'charter_commands receipts are immutable and cannot be truncated';
END;
$$;

CREATE OR REPLACE TRIGGER charter_commands_no_truncate
BEFORE TRUNCATE ON {schema}.charter_commands
FOR EACH STATEMENT EXECUTE FUNCTION {schema}.charter_commands_no_truncate();
