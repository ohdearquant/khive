-- Postgres schema-qualified lookup for live feedback target resolution.
SELECT id FROM {schema}./* table */ WHERE id = ?1 AND deleted_at IS NULL LIMIT 1
