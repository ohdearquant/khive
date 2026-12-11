-- Operation definitions and shared append-only mutation refusal (ADR-228, R7).
--
-- Every object is schema-qualified with {schema}.<name>. Text columns compared
-- byte by byte in SQLite use COLLATE "C"; integers are BIGINT and blobs BYTEA.
-- Static column types replace SQLite's typeof() checks while preserving all
-- value checks, primary keys, and append-only trigger refusals.

CREATE OR REPLACE FUNCTION {schema}.operation_refuse_mutation() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION '%', TG_ARGV[0];
END;
$$;

CREATE TABLE IF NOT EXISTS {schema}.operation_definitions (
    namespace        TEXT COLLATE "C" NOT NULL CHECK (length(namespace) > 0),
    definition_id    TEXT COLLATE "C" NOT NULL CHECK (length(definition_id) > 0),
    version          BIGINT NOT NULL CHECK (version > 0),
    kind             TEXT COLLATE "C" NOT NULL CHECK (kind IN ('operation_type', 'step_type')),
    digest           TEXT COLLATE "C" NOT NULL CHECK (length(digest) > 0),
    definition_bytes BYTEA NOT NULL,
    source_bytes     TEXT NOT NULL,
    created_at_us    BIGINT NOT NULL CHECK (created_at_us >= 0),
    published_by     TEXT COLLATE "C",
    proposal_id      TEXT COLLATE "C",
    PRIMARY KEY (namespace, definition_id, version)
);

-- ADR-228 (Versions, R7): "The Postgres schema carries the same table and the
-- same refusals of a repeated insert, an update and a delete, as triggers."
-- A transaction-scoped advisory lock per (schema, namespace, definition_id)
-- serializes concurrent writers so one definition id keeps one kind under
-- READ COMMITTED.
CREATE OR REPLACE FUNCTION {schema}.operation_definitions_before_insert() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM pg_catalog.pg_advisory_xact_lock(
        pg_catalog.hashtext('khive_operation_definitions_one_kind'),
        pg_catalog.hashtext(pg_catalog.json_build_array(TG_TABLE_SCHEMA, NEW.namespace, NEW.definition_id)::text)
    );

    IF EXISTS (
        SELECT 1 FROM {schema}.operation_definitions
        WHERE namespace = NEW.namespace
          AND definition_id = NEW.definition_id
          AND version = NEW.version
    ) THEN
        RAISE EXCEPTION 'operation definitions are immutable';
    END IF;

    IF EXISTS (
        SELECT 1 FROM {schema}.operation_definitions
        WHERE namespace = NEW.namespace
          AND definition_id = NEW.definition_id
          AND kind <> NEW.kind
    ) THEN
        RAISE EXCEPTION 'an operation definition id keeps one kind';
    END IF;

    RETURN NEW;
END;
$$;

CREATE OR REPLACE TRIGGER operation_definitions_before_insert
BEFORE INSERT ON {schema}.operation_definitions
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_definitions_before_insert();

CREATE OR REPLACE TRIGGER operation_definitions_no_update
BEFORE UPDATE ON {schema}.operation_definitions
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_refuse_mutation('operation definitions are immutable');

CREATE OR REPLACE TRIGGER operation_definitions_no_delete
BEFORE DELETE ON {schema}.operation_definitions
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_refuse_mutation('operation definitions are immutable');

CREATE OR REPLACE TRIGGER operation_definitions_no_truncate
BEFORE TRUNCATE ON {schema}.operation_definitions
FOR EACH STATEMENT EXECUTE FUNCTION {schema}.operation_refuse_mutation('operation_definitions is immutable and cannot be truncated');
