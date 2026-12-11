-- Knowledge pack corpus and section tables in Postgres form.
--
-- Every object is written {schema}.<name>; text columns compared byte by byte
-- in SQLite carry COLLATE "C", integers are BIGINT, and blobs are BYTEA.
-- FTS5 virtual tables (fts_knowledge, fts_sections), their shadow tables, the
-- filtered external-content view, and their sync triggers have no counterpart
-- here because text search uses the Postgres store's own search surface.

CREATE TABLE IF NOT EXISTS {schema}.knowledge_atoms (
    id          TEXT COLLATE "C" PRIMARY KEY,
    namespace   TEXT COLLATE "C" NOT NULL,
    slug        TEXT COLLATE "C" NOT NULL,
    name        TEXT COLLATE "C" NOT NULL,
    content     TEXT NOT NULL DEFAULT '',
    tags        TEXT COLLATE "C" NOT NULL DEFAULT '[]',
    properties  TEXT,
    finalized   BIGINT NOT NULL DEFAULT 0,
    status      TEXT COLLATE "C" NOT NULL DEFAULT 'draft',
    source_uri  TEXT COLLATE "C",
    source_type TEXT COLLATE "C",
    created_at  BIGINT NOT NULL,
    updated_at  BIGINT NOT NULL,
    deleted_at  BIGINT
);

CREATE INDEX IF NOT EXISTS idx_knowledge_atoms_ns
    ON {schema}.knowledge_atoms (namespace);
CREATE INDEX IF NOT EXISTS idx_knowledge_atoms_ns_created
    ON {schema}.knowledge_atoms (namespace, created_at DESC);
CREATE UNIQUE INDEX IF NOT EXISTS idx_knowledge_atoms_ns_slug
    ON {schema}.knowledge_atoms (namespace, slug);
CREATE INDEX IF NOT EXISTS idx_knowledge_atoms_ns_status
    ON {schema}.knowledge_atoms (namespace, status);
CREATE INDEX IF NOT EXISTS idx_knowledge_atoms_ns_live_counts
    ON {schema}.knowledge_atoms (namespace, deleted_at, status, tags, finalized);
CREATE INDEX IF NOT EXISTS idx_knowledge_atoms_cursor
    ON {schema}.knowledge_atoms (namespace, created_at, id)
    WHERE deleted_at IS NULL;

CREATE TABLE IF NOT EXISTS {schema}.knowledge_domains (
    id          TEXT COLLATE "C" PRIMARY KEY,
    namespace   TEXT COLLATE "C" NOT NULL,
    slug        TEXT COLLATE "C" NOT NULL,
    name        TEXT COLLATE "C" NOT NULL,
    description TEXT,
    tags        TEXT NOT NULL DEFAULT '[]',
    members     TEXT NOT NULL DEFAULT '[]',
    status      TEXT COLLATE "C" NOT NULL DEFAULT 'draft',
    created_at  BIGINT NOT NULL,
    updated_at  BIGINT NOT NULL,
    deleted_at  BIGINT
);

CREATE INDEX IF NOT EXISTS idx_knowledge_domains_ns
    ON {schema}.knowledge_domains (namespace);
CREATE UNIQUE INDEX IF NOT EXISTS idx_knowledge_domains_ns_slug
    ON {schema}.knowledge_domains (namespace, slug);
CREATE INDEX IF NOT EXISTS idx_knowledge_domains_ns_status
    ON {schema}.knowledge_domains (namespace, status);
CREATE INDEX IF NOT EXISTS idx_knowledge_domains_cursor
    ON {schema}.knowledge_domains (namespace, created_at, id)
    WHERE deleted_at IS NULL;

CREATE TABLE IF NOT EXISTS {schema}.knowledge_sections (
    id           TEXT COLLATE "C" PRIMARY KEY,
    atom_id      TEXT COLLATE "C" NOT NULL,
    namespace    TEXT COLLATE "C" NOT NULL,
    section_type TEXT COLLATE "C" NOT NULL,
    heading      TEXT COLLATE "C" NOT NULL DEFAULT '',
    content      TEXT NOT NULL DEFAULT '',
    content_hash TEXT COLLATE "C" NOT NULL DEFAULT '',
    tokens       BIGINT NOT NULL DEFAULT 0,
    sort_order   BIGINT NOT NULL DEFAULT 0,
    status       TEXT COLLATE "C" NOT NULL DEFAULT 'draft',
    embedding    BYTEA,
    created_at   BIGINT NOT NULL,
    updated_at   BIGINT NOT NULL,
    FOREIGN KEY (atom_id) REFERENCES {schema}.knowledge_atoms (id),
    UNIQUE (atom_id, content_hash)
);

CREATE INDEX IF NOT EXISTS idx_knowledge_sections_atom
    ON {schema}.knowledge_sections (atom_id);
CREATE INDEX IF NOT EXISTS idx_knowledge_sections_ns_atom
    ON {schema}.knowledge_sections (namespace, atom_id);
CREATE INDEX IF NOT EXISTS idx_knowledge_sections_ns_type
    ON {schema}.knowledge_sections (namespace, section_type);
CREATE INDEX IF NOT EXISTS idx_knowledge_sections_status
    ON {schema}.knowledge_sections (status);
