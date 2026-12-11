-- Charter definitions and vocabularies in Postgres form (ADR-228).
--
-- Every object is qualified as {schema}.<name>. Text columns compared byte by
-- byte use COLLATE "C" so equality and order match SQLite's BINARY collation.
-- Static column types (BIGINT, BYTEA, TEXT) enforce the type checks that SQLite
-- expresses via typeof(...) constraints and triggers.

CREATE TABLE IF NOT EXISTS {schema}.charter_definitions (
    policy_domain           TEXT COLLATE "C" NOT NULL CHECK (pg_catalog.length(policy_domain) > 0),
    charter_id              TEXT COLLATE "C" NOT NULL CHECK (pg_catalog.length(charter_id) > 0),
    version                 BIGINT NOT NULL CHECK (version > 0),
    namespace               TEXT COLLATE "C" NOT NULL,
    schema_version          BIGINT NOT NULL CHECK (schema_version > 0),
    template_id             TEXT COLLATE "C" NOT NULL CHECK (pg_catalog.length(template_id) > 0),
    definition_digest       TEXT COLLATE "C" NOT NULL CHECK (pg_catalog.length(definition_digest) > 0),
    definition_bytes        BYTEA NOT NULL,
    source_bytes            TEXT,
    gate_registry_digest    TEXT COLLATE "C" NOT NULL CHECK (pg_catalog.length(gate_registry_digest) > 0),
    action_contract_version TEXT COLLATE "C" NOT NULL CHECK (pg_catalog.length(action_contract_version) > 0),
    created_at_us           BIGINT NOT NULL CHECK (created_at_us >= 0),
    PRIMARY KEY (policy_domain, charter_id, version),
    UNIQUE (policy_domain, charter_id, version, definition_digest)
);

CREATE OR REPLACE FUNCTION {schema}.charter_definitions_immutable() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'charter definitions are immutable';
END;
$$;

CREATE OR REPLACE TRIGGER charter_definitions_no_update
BEFORE UPDATE ON {schema}.charter_definitions
FOR EACH ROW EXECUTE FUNCTION {schema}.charter_definitions_immutable();

CREATE OR REPLACE TRIGGER charter_definitions_no_delete
BEFORE DELETE ON {schema}.charter_definitions
FOR EACH ROW EXECUTE FUNCTION {schema}.charter_definitions_immutable();

CREATE OR REPLACE FUNCTION {schema}.charter_definitions_no_truncate() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'charter_definitions is immutable and cannot be truncated';
END;
$$;

CREATE OR REPLACE TRIGGER charter_definitions_no_truncate
BEFORE TRUNCATE ON {schema}.charter_definitions
FOR EACH STATEMENT EXECUTE FUNCTION {schema}.charter_definitions_no_truncate();

CREATE TABLE IF NOT EXISTS {schema}.charter_vocabularies (
    policy_domain TEXT COLLATE "C" NOT NULL CHECK (pg_catalog.length(policy_domain) > 0),
    name          TEXT COLLATE "C" NOT NULL CHECK (pg_catalog.length(name) > 0),
    version       BIGINT NOT NULL CHECK (version > 0),
    namespace     TEXT COLLATE "C" NOT NULL,
    source_digest TEXT COLLATE "C" NOT NULL CHECK (pg_catalog.length(source_digest) > 0),
    source_bytes  BYTEA NOT NULL,
    created_at_us BIGINT NOT NULL CHECK (created_at_us >= 0),
    PRIMARY KEY (policy_domain, name, version)
);

CREATE OR REPLACE FUNCTION {schema}.charter_vocabularies_immutable() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'charter vocabularies are immutable';
END;
$$;

CREATE OR REPLACE TRIGGER charter_vocabularies_no_update
BEFORE UPDATE ON {schema}.charter_vocabularies
FOR EACH ROW EXECUTE FUNCTION {schema}.charter_vocabularies_immutable();

CREATE OR REPLACE TRIGGER charter_vocabularies_no_delete
BEFORE DELETE ON {schema}.charter_vocabularies
FOR EACH ROW EXECUTE FUNCTION {schema}.charter_vocabularies_immutable();

CREATE OR REPLACE FUNCTION {schema}.charter_vocabularies_no_truncate() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'charter_vocabularies is immutable and cannot be truncated';
END;
$$;

CREATE OR REPLACE TRIGGER charter_vocabularies_no_truncate
BEFORE TRUNCATE ON {schema}.charter_vocabularies
FOR EACH STATEMENT EXECUTE FUNCTION {schema}.charter_vocabularies_no_truncate();
