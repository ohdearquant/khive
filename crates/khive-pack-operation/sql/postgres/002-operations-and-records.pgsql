-- Operations, their append-only record log, and record actors (ADR-228, R6).
--
-- Operations pin an immutable definition version or stay untyped. Records are
-- numbered densely from 1 per operation and carry an optional recording actor.

CREATE TABLE IF NOT EXISTS {schema}.operations (
    operation_id         TEXT COLLATE "C" NOT NULL PRIMARY KEY CHECK (length(operation_id) > 0),
    namespace            TEXT COLLATE "C" NOT NULL CHECK (length(namespace) > 0),
    definition_namespace TEXT COLLATE "C",
    definition_id        TEXT COLLATE "C",
    definition_version   BIGINT,
    definition_digest    TEXT COLLATE "C",
    parent_operation_id  TEXT COLLATE "C",
    opened_by            TEXT COLLATE "C" NOT NULL CHECK (length(opened_by) > 0),
    opened_at_us         BIGINT NOT NULL CHECK (opened_at_us >= 0),
    recorded_at_us       BIGINT,
    CHECK (
        (definition_namespace IS NULL AND definition_id IS NULL
            AND definition_version IS NULL AND definition_digest IS NULL)
        OR (definition_namespace IS NOT NULL AND definition_id IS NOT NULL
            AND definition_version IS NOT NULL AND definition_digest IS NOT NULL)
    ),
    CHECK (definition_namespace IS NULL OR definition_namespace <> namespace),
    CHECK (parent_operation_id IS NULL OR parent_operation_id <> operation_id),
    FOREIGN KEY (definition_namespace, definition_id, definition_version)
        REFERENCES {schema}.operation_definitions (namespace, definition_id, version),
    FOREIGN KEY (parent_operation_id) REFERENCES {schema}.operations (operation_id)
);

CREATE OR REPLACE FUNCTION {schema}.operations_no_replace() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM {schema}.operations
        WHERE operation_id = NEW.operation_id
    ) THEN
        RAISE EXCEPTION 'operations are append-only';
    END IF;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE TRIGGER operations_no_replace
BEFORE INSERT ON {schema}.operations
FOR EACH ROW EXECUTE FUNCTION {schema}.operations_no_replace();

CREATE OR REPLACE TRIGGER operations_no_update
BEFORE UPDATE ON {schema}.operations
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_refuse_mutation('operations are append-only');

CREATE OR REPLACE TRIGGER operations_no_delete
BEFORE DELETE ON {schema}.operations
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_refuse_mutation('operations are append-only');

CREATE OR REPLACE TRIGGER operations_no_truncate
BEFORE TRUNCATE ON {schema}.operations
FOR EACH STATEMENT EXECUTE FUNCTION {schema}.operation_refuse_mutation('operations is append-only and cannot be truncated');

CREATE TABLE IF NOT EXISTS {schema}.operation_records (
    operation_id        TEXT COLLATE "C" NOT NULL,
    sequence            BIGINT NOT NULL CHECK (sequence > 0),
    namespace           TEXT COLLATE "C" NOT NULL CHECK (length(namespace) > 0),
    kind                TEXT COLLATE "C" NOT NULL CHECK (kind IN
        ('binding', 'document', 'fact', 'act', 'observation', 'variant', 'typing', 'goal')),
    caller_key          TEXT COLLATE "C" NOT NULL CHECK (length(caller_key) > 0),
    payload_digest      TEXT COLLATE "C" NOT NULL CHECK (length(payload_digest) > 0),
    payload_bytes       BYTEA NOT NULL,
    observed_at_us      BIGINT NOT NULL CHECK (observed_at_us >= 0),
    recorded_at_us      BIGINT NOT NULL CHECK (recorded_at_us >= 0),
    supersedes_sequence BIGINT CHECK (supersedes_sequence > 0 AND supersedes_sequence < sequence),
    PRIMARY KEY (operation_id, sequence),
    UNIQUE (operation_id, caller_key),
    FOREIGN KEY (operation_id) REFERENCES {schema}.operations (operation_id),
    FOREIGN KEY (operation_id, supersedes_sequence)
        REFERENCES {schema}.operation_records (operation_id, sequence)
);

CREATE INDEX IF NOT EXISTS operation_binding_sequence
    ON {schema}.operation_records (operation_id, sequence)
    WHERE kind = 'binding';

-- ADR-228 (Concurrent writers, R6): "an operation's next record takes a row
-- lock on that operation and a unique constraint on its sequence".
-- Taking FOR NO KEY UPDATE on the parent row in {schema}.operations serializes
-- concurrent record inserts for the same operation without blocking foreign-key
-- references from child operations; PRIMARY KEY (operation_id, sequence) keeps
-- the sequence unique on the table.
CREATE OR REPLACE FUNCTION {schema}.operation_records_before_insert() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    op_namespace TEXT COLLATE "C";
    next_seq     BIGINT;
BEGIN
    SELECT namespace INTO op_namespace
    FROM {schema}.operations
    WHERE operation_id = NEW.operation_id
    FOR NO KEY UPDATE;

    IF NOT FOUND OR op_namespace IS DISTINCT FROM NEW.namespace THEN
        RAISE EXCEPTION 'an operation record lives in its operation''s namespace';
    END IF;

    IF EXISTS (
        SELECT 1 FROM {schema}.operation_records
        WHERE operation_id = NEW.operation_id
          AND (sequence = NEW.sequence OR caller_key = NEW.caller_key)
    ) THEN
        RAISE EXCEPTION 'operation records are immutable';
    END IF;

    SELECT COALESCE(pg_catalog.max(sequence), 0) + 1 INTO next_seq
    FROM {schema}.operation_records
    WHERE operation_id = NEW.operation_id;

    IF NEW.sequence IS DISTINCT FROM next_seq THEN
        RAISE EXCEPTION 'operation record sequence must be dense';
    END IF;

    RETURN NEW;
END;
$$;

CREATE OR REPLACE TRIGGER operation_records_before_insert
BEFORE INSERT ON {schema}.operation_records
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_records_before_insert();

CREATE OR REPLACE TRIGGER operation_records_no_update
BEFORE UPDATE ON {schema}.operation_records
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_refuse_mutation('operation records are immutable');

CREATE OR REPLACE TRIGGER operation_records_no_delete
BEFORE DELETE ON {schema}.operation_records
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_refuse_mutation('operation records are immutable');

CREATE OR REPLACE TRIGGER operation_records_no_truncate
BEFORE TRUNCATE ON {schema}.operation_records
FOR EACH STATEMENT EXECUTE FUNCTION {schema}.operation_refuse_mutation('operation_records is immutable and cannot be truncated');

CREATE TABLE IF NOT EXISTS {schema}.operation_record_actors (
    operation_id TEXT COLLATE "C" NOT NULL,
    sequence     BIGINT NOT NULL CHECK (sequence > 0),
    namespace    TEXT COLLATE "C" NOT NULL CHECK (length(namespace) > 0),
    recorded_by  TEXT COLLATE "C" NOT NULL CHECK (length(recorded_by) > 0),
    PRIMARY KEY (operation_id, sequence),
    FOREIGN KEY (operation_id, sequence)
        REFERENCES {schema}.operation_records (operation_id, sequence)
);

CREATE OR REPLACE FUNCTION {schema}.operation_record_actors_before_insert() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM {schema}.operation_record_actors
        WHERE operation_id = NEW.operation_id
          AND sequence = NEW.sequence
    ) THEN
        RAISE EXCEPTION 'operation record actors are immutable';
    END IF;

    IF NOT EXISTS (
        SELECT 1 FROM {schema}.operation_records
        WHERE operation_id = NEW.operation_id
          AND sequence = NEW.sequence
          AND namespace = NEW.namespace
    ) THEN
        RAISE EXCEPTION 'an operation record actor names a record in its namespace';
    END IF;

    RETURN NEW;
END;
$$;

CREATE OR REPLACE TRIGGER operation_record_actors_before_insert
BEFORE INSERT ON {schema}.operation_record_actors
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_record_actors_before_insert();

CREATE OR REPLACE TRIGGER operation_record_actors_no_update
BEFORE UPDATE ON {schema}.operation_record_actors
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_refuse_mutation('operation record actors are immutable');

CREATE OR REPLACE TRIGGER operation_record_actors_no_delete
BEFORE DELETE ON {schema}.operation_record_actors
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_refuse_mutation('operation record actors are immutable');

CREATE OR REPLACE TRIGGER operation_record_actors_no_truncate
BEFORE TRUNCATE ON {schema}.operation_record_actors
FOR EACH STATEMENT EXECUTE FUNCTION {schema}.operation_refuse_mutation('operation_record_actors is immutable and cannot be truncated');
