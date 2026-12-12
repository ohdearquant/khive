-- GTD lifecycle audit table (ADR-019, ADR-228), in Postgres form.
--
-- Every object is written {schema}.<name>. Text columns compared byte by byte
-- (note UUIDs, lifecycle state tokens, namespace) use COLLATE "C" so equality
-- and order match SQLite's BINARY collation. Integer microsecond timestamps
-- use BIGINT.

CREATE TABLE IF NOT EXISTS {schema}.gtd_lifecycle_audit (
    note_id    TEXT COLLATE "C" NOT NULL,
    from_state TEXT COLLATE "C" NOT NULL,
    to_state   TEXT COLLATE "C" NOT NULL,
    note       TEXT,
    at         BIGINT NOT NULL,
    namespace  TEXT COLLATE "C"
);

CREATE INDEX IF NOT EXISTS idx_gtd_audit_note
    ON {schema}.gtd_lifecycle_audit (note_id, at DESC);
