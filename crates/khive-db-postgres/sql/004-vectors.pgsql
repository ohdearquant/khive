-- Dense vector storage metadata (ADR-228).
--
-- Per-(model_key, dimensions) vector tables are created lazily inside a write
-- transaction on first use so each table carries a fixed vector(N) column and
-- an HNSW cosine index without fixing model dimensions at migration time.
--
-- Nothing here needs the pgvector extension: a store opens, migrates and serves
-- the graph and text search without it. The first vector write creates the
-- extension inside its own write transaction (src/vector.rs), and vector reads
-- with no registered table return no hits.

-- Embedding model registry, matching the SQLite backend's _embedding_models table.
CREATE TABLE IF NOT EXISTS {schema}._embedding_models (
    id            BYTEA PRIMARY KEY,
    engine_name   TEXT COLLATE "C" NOT NULL,
    model_id      TEXT COLLATE "C" NOT NULL,
    key_version   TEXT COLLATE "C" NOT NULL,
    dim           BIGINT NOT NULL,
    output_dim    BIGINT,
    status        TEXT COLLATE "C" NOT NULL
        CHECK (status IN ('pending', 'active', 'superseded', 'archived')),
    activated_at  BIGINT,
    superseded_at BIGINT,
    superseded_by BYTEA,
    canonical_key BYTEA NOT NULL UNIQUE,
    created_at    BIGINT NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_embed_models_one_active
    ON {schema}._embedding_models (engine_name) WHERE status = 'active';
CREATE INDEX IF NOT EXISTS idx_embed_models_engine_status
    ON {schema}._embedding_models (engine_name, status);

-- Registry of per-(model_key, dimensions) pgvector tables created in this schema.
CREATE TABLE IF NOT EXISTS {schema}.vector_tables (
    model_key  TEXT COLLATE "C" NOT NULL,
    dimensions INTEGER NOT NULL CHECK (dimensions > 0),
    table_name TEXT COLLATE "C" NOT NULL UNIQUE,
    created_at BIGINT NOT NULL,
    PRIMARY KEY (model_key, dimensions)
);

-- Digest-bound provenance sidecar for vectors stored in per-(model_key, dimensions) tables.
CREATE TABLE IF NOT EXISTS {schema}.vector_provenance (
    model_key        TEXT COLLATE "C" NOT NULL,
    dimensions       INTEGER NOT NULL CHECK (dimensions > 0),
    subject_id       TEXT COLLATE "C" NOT NULL,
    namespace        TEXT COLLATE "C" NOT NULL,
    embedding_digest TEXT COLLATE "C" NOT NULL
        CHECK (length(embedding_digest) = 64 AND embedding_digest ~ '^[0-9a-f]{64}$'),
    text_fingerprint TEXT COLLATE "C"
        CHECK (
            text_fingerprint IS NULL
            OR (length(text_fingerprint) = 64 AND text_fingerprint ~ '^[0-9a-f]{64}$')
        ),
    updated_at       TEXT COLLATE "C",
    PRIMARY KEY (model_key, dimensions, subject_id)
);

CREATE INDEX IF NOT EXISTS idx_vector_provenance_ns
    ON {schema}.vector_provenance (model_key, dimensions, namespace, subject_id);
