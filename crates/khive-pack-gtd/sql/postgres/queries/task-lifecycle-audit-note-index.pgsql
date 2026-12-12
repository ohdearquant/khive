-- Postgres qualifies the table with the store schema; the SQLite file is also executed directly by PackSchemaPlan without render_sql.
CREATE INDEX IF NOT EXISTS idx_gtd_audit_note
    ON {schema}.gtd_lifecycle_audit (note_id, at DESC)
