-- Immutable operation definitions (ADR-228, R7), in Postgres form.
--
-- Every object is written {schema}.<name>; the migration runner puts the
-- configured schema, quoted, in place of {schema} and never changes the
-- search path. Text columns that SQLite compares byte by byte are COLLATE "C".
-- Once inserted, a row cannot be updated, deleted, truncated, or replaced;
-- a second insert of an existing (namespace, definition_id, version) hits the
-- primary key and raises unique_violation (SQLSTATE 23505).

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

-- Every version of one (namespace, definition_id) keeps the same kind.
-- A transaction-scoped advisory lock on (schema, namespace, definition_id)
-- serializes concurrent first inserts under READ COMMITTED without holding
-- session state; a duplicate (namespace, definition_id, version) is left to
-- the primary key so it always raises unique_violation (SQLSTATE 23505).
CREATE OR REPLACE FUNCTION {schema}.operation_definitions_one_kind() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM pg_catalog.pg_advisory_xact_lock(
        pg_catalog.hashtext(TG_TABLE_SCHEMA || '/' || NEW.namespace),
        pg_catalog.hashtext(NEW.definition_id)
    );
    IF EXISTS (
        SELECT 1 FROM {schema}.operation_definitions
        WHERE namespace = NEW.namespace
          AND definition_id = NEW.definition_id
          AND version <> NEW.version
          AND kind <> NEW.kind
    ) THEN
        RAISE EXCEPTION 'an operation definition id keeps one kind';
    END IF;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE TRIGGER operation_definitions_one_kind
BEFORE INSERT ON {schema}.operation_definitions
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_definitions_one_kind();

-- Operation definitions are insert-once: updates, deletes and truncates fail.
CREATE OR REPLACE FUNCTION {schema}.operation_definitions_immutable() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'operation definitions are immutable';
END;
$$;

CREATE OR REPLACE TRIGGER operation_definitions_no_update
BEFORE UPDATE ON {schema}.operation_definitions
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_definitions_immutable();

CREATE OR REPLACE TRIGGER operation_definitions_no_delete
BEFORE DELETE ON {schema}.operation_definitions
FOR EACH ROW EXECUTE FUNCTION {schema}.operation_definitions_immutable();

CREATE OR REPLACE TRIGGER operation_definitions_no_truncate
BEFORE TRUNCATE ON {schema}.operation_definitions
FOR EACH STATEMENT EXECUTE FUNCTION {schema}.operation_definitions_immutable();
