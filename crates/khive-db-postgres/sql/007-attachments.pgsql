-- Role-keyed binary attachments for entity and note records (Postgres form of
-- SQLite's attachments table after migration 047).
--
-- Every object is written {schema}.<name>; the migration runner puts the
-- configured schema, quoted, in place of {schema} and never changes the
-- search path. Identifiers and constrained text columns use COLLATE "C" so
-- equality, regex ranges and ORDER BY match SQLite's BINARY collation byte for
-- byte.
--
-- SQLite's blob_gc_claims fencing triggers and attachment_quarantine table are
-- not created here because neither blob_gc_claims nor attachment_quarantine
-- exists in this Postgres schema.

CREATE TABLE IF NOT EXISTS {schema}.attachments (
    record_uuid TEXT COLLATE "C" NOT NULL,
    substrate   TEXT COLLATE "C" NOT NULL
        CONSTRAINT attachments_substrate_check CHECK (substrate IN ('entity', 'note')),
    role        TEXT COLLATE "C" NOT NULL
        CONSTRAINT attachments_role_check CHECK (
            char_length(role) > 0
            AND role !~ '[\u0001-\u001f\u007f-\u009f]'
        ),
    content_ref TEXT COLLATE "C" NOT NULL
        CONSTRAINT attachments_content_ref_check CHECK (
            char_length(content_ref) = 64
            AND content_ref ~ '\A[0-9a-f]{64}\Z'
        ),
    media_type  TEXT COLLATE "C",
    size_bytes  BIGINT
        CONSTRAINT attachments_size_bytes_check CHECK (size_bytes IS NULL OR size_bytes >= 0),
    created_at  BIGINT NOT NULL,
    CONSTRAINT attachments_pkey PRIMARY KEY (record_uuid, role)
);

CREATE INDEX IF NOT EXISTS idx_attachments_content_ref
    ON {schema}.attachments (content_ref);
