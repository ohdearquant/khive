-- Full-text search and trigram fuzzy name matching (ADR-228, R3).
--
-- Every object lives in {schema}; the migration runner substitutes the quoted
-- schema name and never changes search_path. Full-text search maintains two
-- GIN-indexed tsvector columns on text_documents (title weight A, body weight B):
--   - search_tsv: English text search configuration (Snowball stemming and
--     English stop words) over CJK/Latin boundary-separated text so English
--     queries match both English and mixed CJK+Latin documents.
--   - search_ngram_tsv: language-neutral positional unigram+bigram CJK and
--     lowercased simple-token tsvector serving unspaced CJK substrings, mixed
--     CJK+Latin text, and non-English scripts across Plain, Phrase, and AnyTerm
--     modes without English stop-word deletion or Snowball distortion.
-- Trigram GIN indexes serve fuzzy matching on entity names, entity aliases,
-- note names, and indexed document text.

CREATE TABLE IF NOT EXISTS {schema}.text_documents (
    namespace        TEXT COLLATE "C" NOT NULL,
    subject_id       TEXT COLLATE "C" NOT NULL,
    kind             TEXT COLLATE "C" NOT NULL,
    record_kind      TEXT COLLATE "C",
    title            TEXT NOT NULL DEFAULT '',
    body             TEXT NOT NULL DEFAULT '',
    tags             TEXT NOT NULL DEFAULT '[]',
    metadata         TEXT,
    updated_at       BIGINT NOT NULL,
    search_tsv       tsvector NOT NULL DEFAULT ''::tsvector,
    search_ngram_tsv tsvector NOT NULL DEFAULT ''::tsvector,
    PRIMARY KEY (namespace, subject_id)
);

CREATE INDEX IF NOT EXISTS idx_text_documents_search_tsv
    ON {schema}.text_documents USING GIN (search_tsv);
CREATE INDEX IF NOT EXISTS idx_text_documents_search_ngram_tsv
    ON {schema}.text_documents USING GIN (search_ngram_tsv);
CREATE INDEX IF NOT EXISTS idx_text_documents_subject_id
    ON {schema}.text_documents (subject_id);
CREATE INDEX IF NOT EXISTS idx_text_documents_ns_kind
    ON {schema}.text_documents (namespace, kind);
CREATE INDEX IF NOT EXISTS idx_text_documents_ns_record_kind
    ON {schema}.text_documents (namespace, record_kind)
    WHERE record_kind IS NOT NULL;

-- Ensure pg_trgm is installed before creating trigram GIN indexes. Extensions
-- are database-wide singletons, so a transaction-scoped advisory lock
-- serializes concurrent first-time installers across schemas. When the
-- extension is absent and the connecting role cannot install it, fail with an
-- actionable message rather than a raw privilege error.
DO $$
DECLARE
    trgm_schema TEXT;
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_extension WHERE extname = 'pg_trgm') THEN
        PERFORM pg_catalog.pg_advisory_xact_lock(
            pg_catalog.hashtext('khive-db-postgres/extension/pg_trgm')::bigint
        );
        IF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_extension WHERE extname = 'pg_trgm') THEN
            BEGIN
                CREATE EXTENSION IF NOT EXISTS pg_trgm;
            EXCEPTION
                WHEN insufficient_privilege THEN
                    RAISE EXCEPTION
                        'migration 002-text-search requires the pg_trgm extension, which is not installed and the current role lacks privilege to create it; have a database administrator run CREATE EXTENSION pg_trgm'
                        USING ERRCODE = 'insufficient_privilege';
                WHEN undefined_file THEN
                    RAISE EXCEPTION
                        'migration 002-text-search requires the pg_trgm extension, which is not available on this Postgres server; install the postgresql-contrib package and run CREATE EXTENSION pg_trgm'
                        USING ERRCODE = 'undefined_file';
            END;
        END IF;
    END IF;

    SELECT n.nspname INTO trgm_schema
    FROM pg_catalog.pg_extension e
    JOIN pg_catalog.pg_namespace n ON n.oid = e.extnamespace
    WHERE e.extname = 'pg_trgm';

    EXECUTE format(
        'CREATE INDEX IF NOT EXISTS idx_entities_name_trgm ON {schema}.entities USING GIN (name %I.gin_trgm_ops)',
        trgm_schema
    );
    EXECUTE format(
        'CREATE INDEX IF NOT EXISTS idx_entities_name_lower_trgm ON {schema}.entities USING GIN (lower(name) %I.gin_trgm_ops)',
        trgm_schema
    );
    EXECUTE format(
        'CREATE INDEX IF NOT EXISTS idx_entity_aliases_alias_trgm ON {schema}.entity_aliases USING GIN (alias %I.gin_trgm_ops)',
        trgm_schema
    );
    EXECUTE format(
        'CREATE INDEX IF NOT EXISTS idx_notes_name_trgm ON {schema}.notes USING GIN (name %I.gin_trgm_ops) WHERE name IS NOT NULL',
        trgm_schema
    );
    EXECUTE format(
        'CREATE INDEX IF NOT EXISTS idx_text_documents_title_trgm ON {schema}.text_documents USING GIN (title %I.gin_trgm_ops)',
        trgm_schema
    );
    EXECUTE format(
        'CREATE INDEX IF NOT EXISTS idx_text_documents_body_trgm ON {schema}.text_documents USING GIN (body %I.gin_trgm_ops)',
        trgm_schema
    );
END;
$$;
