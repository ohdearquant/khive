-- Core and knowledge graph tables (ADR-228 slice 1), in Postgres form.
--
-- Every object is written {schema}.<name>; the migration runner puts the
-- configured schema, quoted, in place of {schema} and never changes the
-- search path. Every text column carries COLLATE "C", so equality and order
-- agree with SQLite's BINARY collation, and lower() folds ASCII letters only,
-- as SQLite's LOWER does. Integer columns are BIGINT, REAL columns DOUBLE
-- PRECISION and BLOB columns BYTEA.
--
-- Indexes on JSON paths inside properties and payload serve message, task
-- and search plans that later slices bring; they are left out here.

CREATE TABLE IF NOT EXISTS {schema}.entities (
    id             TEXT COLLATE "C" PRIMARY KEY,
    namespace      TEXT COLLATE "C" NOT NULL,
    kind           TEXT COLLATE "C" NOT NULL,
    entity_type    TEXT COLLATE "C",
    name           TEXT COLLATE "C" NOT NULL,
    description    TEXT COLLATE "C",
    properties     TEXT COLLATE "C",
    tags           TEXT COLLATE "C" NOT NULL DEFAULT '[]',
    created_at     BIGINT NOT NULL,
    updated_at     BIGINT NOT NULL,
    version        BIGINT NOT NULL DEFAULT 1,
    deleted_at     BIGINT,
    merged_into    TEXT COLLATE "C",
    merge_event_id TEXT COLLATE "C",
    content_ref    TEXT COLLATE "C"
);

CREATE INDEX IF NOT EXISTS idx_entities_namespace ON {schema}.entities (namespace);
CREATE INDEX IF NOT EXISTS idx_entities_kind ON {schema}.entities (namespace, kind);
CREATE INDEX IF NOT EXISTS idx_entities_kind_entity_type ON {schema}.entities (namespace, kind, entity_type);
CREATE INDEX IF NOT EXISTS idx_entities_name ON {schema}.entities (namespace, name);
CREATE INDEX IF NOT EXISTS idx_entities_name_ci ON {schema}.entities (namespace, lower(name));
CREATE INDEX IF NOT EXISTS idx_entities_created ON {schema}.entities (created_at DESC);
CREATE INDEX IF NOT EXISTS idx_entities_merged_into ON {schema}.entities (namespace, merged_into);
CREATE INDEX IF NOT EXISTS idx_entities_content_ref ON {schema}.entities (content_ref)
    WHERE content_ref IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_entities_live_namespace_order
    ON {schema}.entities (namespace, created_at DESC, id DESC) WHERE deleted_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_entities_live_namespace_type_order
    ON {schema}.entities (namespace, entity_type, created_at DESC, id DESC) WHERE deleted_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_entities_live_namespace_kind_order
    ON {schema}.entities (namespace, kind, created_at DESC, id DESC) WHERE deleted_at IS NULL;

CREATE TABLE IF NOT EXISTS {schema}.entities_seq (
    seq       BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    entity_id TEXT COLLATE "C" NOT NULL UNIQUE
);

CREATE OR REPLACE FUNCTION {schema}.assign_entity_list_seq() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO {schema}.entities_seq (entity_id) VALUES (NEW.id)
    ON CONFLICT (entity_id) DO NOTHING;
    RETURN NULL;
END;
$$;

CREATE OR REPLACE TRIGGER assign_entity_list_seq
AFTER INSERT ON {schema}.entities
FOR EACH ROW EXECUTE FUNCTION {schema}.assign_entity_list_seq();

-- The row version starts at 1 and advances by exactly one on each update.
CREATE OR REPLACE FUNCTION {schema}.entities_version_guard() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'INSERT' THEN
        IF NEW.version IS DISTINCT FROM 1 THEN
            RAISE EXCEPTION 'entity insert version must be 1';
        END IF;
    ELSIF OLD.version = 9223372036854775807 THEN
        RAISE EXCEPTION 'entity update version must advance by exactly one';
    ELSIF NEW.version IS DISTINCT FROM OLD.version + 1 THEN
        RAISE EXCEPTION 'entity update version must advance by exactly one';
    END IF;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE TRIGGER entities_version_guard
BEFORE INSERT OR UPDATE ON {schema}.entities
FOR EACH ROW EXECUTE FUNCTION {schema}.entities_version_guard();

-- Caller keys (ADR-221 section 1). A key row stays with its entity through a
-- soft delete, marked released; the unique index binds held rows only.
CREATE TABLE IF NOT EXISTS {schema}.entity_keys (
    namespace   TEXT COLLATE "C" NOT NULL,
    kind        TEXT COLLATE "C" NOT NULL,
    key         TEXT COLLATE "C" NOT NULL,
    entity_id   TEXT COLLATE "C" NOT NULL,
    created_at  BIGINT NOT NULL,
    released_at BIGINT
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_entity_keys_held
    ON {schema}.entity_keys (namespace, kind, key)
    WHERE released_at IS NULL;
CREATE UNIQUE INDEX IF NOT EXISTS idx_entity_keys_entity
    ON {schema}.entity_keys (entity_id, kind, key);

-- A soft delete releases every key the entity holds and a restore takes them
-- back; a key another live entity holds fails idx_entity_keys_held, which
-- aborts the restoring statement whole.
CREATE OR REPLACE FUNCTION {schema}.entity_keys_follow_delete() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.deleted_at IS NULL AND NEW.deleted_at IS NOT NULL THEN
        UPDATE {schema}.entity_keys SET released_at = NEW.deleted_at
        WHERE entity_id = NEW.id AND released_at IS NULL;
    ELSIF OLD.deleted_at IS NOT NULL AND NEW.deleted_at IS NULL THEN
        UPDATE {schema}.entity_keys SET released_at = NULL
        WHERE entity_id = NEW.id AND released_at IS NOT NULL;
    END IF;
    RETURN NULL;
END;
$$;

CREATE OR REPLACE TRIGGER entity_keys_follow_delete
AFTER UPDATE OF deleted_at ON {schema}.entities
FOR EACH ROW EXECUTE FUNCTION {schema}.entity_keys_follow_delete();

-- A live entity holding a key may not change kind, and an entity whose keys
-- were released under another kind may not be restored.
CREATE OR REPLACE FUNCTION {schema}.entity_keys_kind_guard() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.deleted_at IS NULL AND EXISTS (
        SELECT 1 FROM {schema}.entity_keys
        WHERE entity_id = NEW.id
          AND kind <> NEW.kind
          AND (released_at IS NULL OR OLD.deleted_at IS NOT NULL)
    ) THEN
        RAISE EXCEPTION 'entity kind differs from the kind its keys are held under';
    END IF;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE TRIGGER entity_keys_kind_guard
BEFORE UPDATE OF kind, deleted_at ON {schema}.entities
FOR EACH ROW EXECUTE FUNCTION {schema}.entity_keys_kind_guard();

-- Other exact names (ADR-221 section 2). Only the (namespace, entity, alias)
-- triple is unique.
CREATE TABLE IF NOT EXISTS {schema}.entity_aliases (
    namespace  TEXT COLLATE "C" NOT NULL,
    entity_id  TEXT COLLATE "C" NOT NULL,
    alias      TEXT COLLATE "C" NOT NULL,
    origin     TEXT COLLATE "C" NOT NULL CHECK (origin IN ('caller', 'rename', 'merge')),
    created_at BIGINT NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_entity_aliases_entity
    ON {schema}.entity_aliases (namespace, entity_id, alias);
CREATE INDEX IF NOT EXISTS idx_entity_aliases_alias
    ON {schema}.entity_aliases (namespace, alias, entity_id);

-- A hard delete removes the entity's key and alias rows with it.
CREATE OR REPLACE FUNCTION {schema}.entity_rows_follow_hard_delete() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM {schema}.entity_keys WHERE entity_id = OLD.id;
    DELETE FROM {schema}.entity_aliases
    WHERE namespace = OLD.namespace AND entity_id = OLD.id;
    RETURN NULL;
END;
$$;

CREATE OR REPLACE TRIGGER entity_rows_follow_hard_delete
AFTER DELETE ON {schema}.entities
FOR EACH ROW EXECUTE FUNCTION {schema}.entity_rows_follow_hard_delete();

CREATE TABLE IF NOT EXISTS {schema}.graph_edges (
    namespace      TEXT COLLATE "C" NOT NULL,
    id             TEXT COLLATE "C" NOT NULL,
    source_id      TEXT COLLATE "C" NOT NULL,
    target_id      TEXT COLLATE "C" NOT NULL,
    relation       TEXT COLLATE "C" NOT NULL,
    weight         DOUBLE PRECISION NOT NULL DEFAULT 1.0,
    created_at     BIGINT NOT NULL,
    updated_at     BIGINT NOT NULL,
    deleted_at     BIGINT,
    metadata       TEXT COLLATE "C",
    target_backend TEXT COLLATE "C",
    PRIMARY KEY (namespace, id)
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_graph_edges_unique_triple
    ON {schema}.graph_edges (namespace, source_id, target_id, relation);
CREATE UNIQUE INDEX IF NOT EXISTS idx_graph_edges_id_unique ON {schema}.graph_edges (id);
CREATE INDEX IF NOT EXISTS idx_graph_edges_ns_source ON {schema}.graph_edges (namespace, source_id);
CREATE INDEX IF NOT EXISTS idx_graph_edges_ns_target ON {schema}.graph_edges (namespace, target_id);
CREATE INDEX IF NOT EXISTS idx_graph_edges_ns_relation ON {schema}.graph_edges (namespace, relation);
CREATE INDEX IF NOT EXISTS idx_graph_edges_ns_src_rel ON {schema}.graph_edges (namespace, source_id, relation);
CREATE INDEX IF NOT EXISTS idx_graph_edges_ns_tgt_rel ON {schema}.graph_edges (namespace, target_id, relation);
CREATE INDEX IF NOT EXISTS idx_graph_edges_target_relation ON {schema}.graph_edges (target_id, relation);
CREATE INDEX IF NOT EXISTS idx_graph_edges_target_backend ON {schema}.graph_edges (target_backend)
    WHERE target_backend IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_memory_census_edges ON {schema}.graph_edges (namespace, id)
    WHERE relation = 'supersedes' AND deleted_at IS NULL;

CREATE TABLE IF NOT EXISTS {schema}.graph_edges_seq (
    seq     BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    edge_id TEXT COLLATE "C" NOT NULL UNIQUE
);

CREATE OR REPLACE FUNCTION {schema}.assign_graph_edge_list_seq() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO {schema}.graph_edges_seq (edge_id) VALUES (NEW.id)
    ON CONFLICT (edge_id) DO NOTHING;
    RETURN NULL;
END;
$$;

CREATE OR REPLACE TRIGGER assign_graph_edge_list_seq
AFTER INSERT ON {schema}.graph_edges
FOR EACH ROW EXECUTE FUNCTION {schema}.assign_graph_edge_list_seq();

CREATE TABLE IF NOT EXISTS {schema}.notes (
    id             TEXT COLLATE "C" PRIMARY KEY,
    namespace      TEXT COLLATE "C" NOT NULL,
    kind           TEXT COLLATE "C" NOT NULL,
    status         TEXT COLLATE "C" NOT NULL DEFAULT 'active',
    name           TEXT COLLATE "C",
    content        TEXT COLLATE "C" NOT NULL DEFAULT '',
    salience       DOUBLE PRECISION,
    decay_factor   DOUBLE PRECISION,
    expires_at     BIGINT,
    properties     TEXT COLLATE "C",
    created_at     BIGINT NOT NULL,
    updated_at     BIGINT NOT NULL,
    deleted_at     BIGINT,
    key            TEXT COLLATE "C",
    version        BIGINT NOT NULL DEFAULT 1,
    strict_due_key BYTEA,
    due_source     TEXT COLLATE "C"
);

CREATE INDEX IF NOT EXISTS idx_notes_namespace ON {schema}.notes (namespace);
CREATE INDEX IF NOT EXISTS idx_notes_kind ON {schema}.notes (namespace, kind);
CREATE INDEX IF NOT EXISTS idx_notes_created ON {schema}.notes (created_at DESC);
CREATE INDEX IF NOT EXISTS idx_notes_namespace_created
    ON {schema}.notes (namespace, created_at DESC, id ASC)
    WHERE deleted_at IS NULL;
CREATE UNIQUE INDEX IF NOT EXISTS idx_notes_namespace_kind_key
    ON {schema}.notes (namespace, kind, key)
    WHERE key IS NOT NULL AND deleted_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_memory_census_live ON {schema}.notes (namespace, id)
    WHERE kind = 'memory' AND deleted_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_memory_census_targets ON {schema}.notes (id)
    WHERE kind = 'memory';

-- An update that leaves the version as it was advances it by one.
CREATE OR REPLACE FUNCTION {schema}.bump_note_version() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.version = OLD.version THEN
        NEW.version := OLD.version + 1;
    END IF;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE TRIGGER bump_note_version
BEFORE UPDATE ON {schema}.notes
FOR EACH ROW EXECUTE FUNCTION {schema}.bump_note_version();

CREATE TABLE IF NOT EXISTS {schema}.notes_seq (
    seq     BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    note_id TEXT COLLATE "C" NOT NULL UNIQUE
);

CREATE OR REPLACE FUNCTION {schema}.assign_note_list_seq() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO {schema}.notes_seq (note_id) VALUES (NEW.id)
    ON CONFLICT (note_id) DO NOTHING;
    RETURN NULL;
END;
$$;

CREATE OR REPLACE TRIGGER assign_note_list_seq
AFTER INSERT ON {schema}.notes
FOR EACH ROW EXECUTE FUNCTION {schema}.assign_note_list_seq();

CREATE TABLE IF NOT EXISTS {schema}.events (
    id                     TEXT COLLATE "C" PRIMARY KEY,
    namespace              TEXT COLLATE "C" NOT NULL,
    verb                   TEXT COLLATE "C" NOT NULL,
    substrate              TEXT COLLATE "C" NOT NULL,
    actor                  TEXT COLLATE "C" NOT NULL,
    kind                   TEXT COLLATE "C" NOT NULL DEFAULT 'audit',
    outcome                TEXT COLLATE "C" NOT NULL,
    payload                TEXT COLLATE "C" NOT NULL DEFAULT '{}',
    payload_schema_version BIGINT NOT NULL DEFAULT 1,
    profile_state_version  BIGINT,
    duration_us            BIGINT NOT NULL DEFAULT 0,
    target_id              TEXT COLLATE "C",
    session_id             TEXT COLLATE "C",
    aggregate_kind         TEXT COLLATE "C",
    aggregate_id           TEXT COLLATE "C",
    created_at             BIGINT NOT NULL,
    op_index               BIGINT CHECK (op_index IS NULL OR op_index BETWEEN 0 AND 4294967295),
    ref_resolution         TEXT COLLATE "C" CHECK (
        (op_index IS NULL AND ref_resolution IS NULL) OR
        (op_index IS NOT NULL AND ref_resolution IS NOT NULL AND ref_resolution IN ('literal', 'resolved'))
    )
);

CREATE TABLE IF NOT EXISTS {schema}.event_observations (
    event_id      TEXT COLLATE "C" NOT NULL,
    entity_id     TEXT COLLATE "C" NOT NULL,
    referent_kind TEXT COLLATE "C" NOT NULL,
    role          TEXT COLLATE "C" NOT NULL,
    position      BIGINT NOT NULL,
    PRIMARY KEY (event_id, role, position)
);

CREATE INDEX IF NOT EXISTS idx_events_namespace ON {schema}.events (namespace);
CREATE INDEX IF NOT EXISTS idx_events_verb ON {schema}.events (verb);
CREATE INDEX IF NOT EXISTS idx_events_kind ON {schema}.events (kind);
CREATE INDEX IF NOT EXISTS idx_events_substrate ON {schema}.events (substrate);
CREATE INDEX IF NOT EXISTS idx_events_created ON {schema}.events (created_at DESC);
CREATE INDEX IF NOT EXISTS idx_events_ns_created_id ON {schema}.events (namespace, created_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_events_session ON {schema}.events (namespace, session_id, created_at, id);
CREATE INDEX IF NOT EXISTS idx_event_obs_entity ON {schema}.event_observations (entity_id, role);
CREATE INDEX IF NOT EXISTS idx_event_obs_event_role ON {schema}.event_observations (event_id, role);
