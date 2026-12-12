-- Postgres qualifies the table with the store schema, uses ADD COLUMN IF NOT EXISTS, and applies COLLATE "C" to namespace.
ALTER TABLE {schema}.gtd_lifecycle_audit ADD COLUMN IF NOT EXISTS namespace TEXT COLLATE "C"
