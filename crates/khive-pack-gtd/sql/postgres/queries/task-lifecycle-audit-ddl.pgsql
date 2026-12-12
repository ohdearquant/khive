-- Postgres qualifies the table with the store schema, uses BIGINT for microsecond timestamps, and applies COLLATE "C" to key text columns.
CREATE TABLE IF NOT EXISTS {schema}.gtd_lifecycle_audit (
    note_id    TEXT COLLATE "C" NOT NULL,
    from_state TEXT COLLATE "C" NOT NULL,
    to_state   TEXT COLLATE "C" NOT NULL,
    note       TEXT,
    at         BIGINT NOT NULL,
    namespace  TEXT COLLATE "C"
)
