-- Postgres uses IS NOT DISTINCT FROM with explicit casts for nullable parameters, jsonb_set for properties updates, and BIGINT type checks.
UPDATE {schema}.notes
SET created_at = CASE WHEN ?8 = 1 THEN ?9::bigint ELSE created_at END,
    updated_at = CASE WHEN ?10 = 1 THEN ?11::bigint ELSE updated_at END,
    properties = pg_catalog.jsonb_set(
        CASE WHEN ?12 = 1
             THEN pg_catalog.jsonb_set(
                 COALESCE(properties, '{}')::jsonb,
                 ARRAY['status'],
                 pg_catalog.to_jsonb(?13::text),
                 true
             )
             ELSE COALESCE(properties, '{}')::jsonb
        END,
        ARRAY['gtd_repair'],
        ?14::jsonb,
        true
    )::text
WHERE id = ?1
  AND kind = 'task'
  AND deleted_at IS NULL
  AND properties IS NOT DISTINCT FROM ?2::text
  AND version = ?3
  AND created_at IS NOT DISTINCT FROM ?4::bigint
  AND updated_at IS NOT DISTINCT FROM ?5::bigint
  AND 'integer'::text = ?6
  AND 'integer'::text = ?7
