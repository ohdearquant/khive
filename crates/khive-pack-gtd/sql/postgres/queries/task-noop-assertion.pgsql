-- Postgres uses IS NOT DISTINCT FROM with an explicit BIGINT cast for nullable deleted_at and jsonb extraction instead of SQLite json_type/json_extract.
SELECT 1
FROM {schema}.notes
WHERE id = ?1
  AND updated_at = ?2
  AND deleted_at IS NOT DISTINCT FROM ?3::bigint
  AND (
      CASE
          WHEN properties IS NOT NULL
           AND pg_catalog.pg_input_is_valid(properties, 'jsonb')
           AND pg_catalog.jsonb_typeof(properties::jsonb) = 'object'
           AND pg_catalog.jsonb_typeof(properties::jsonb -> 'status') = 'string'
              THEN properties::jsonb ->> 'status'
          ELSE 'inbox'
      END
  ) COLLATE "C" = ?4 COLLATE "C"
  AND version = ?5
