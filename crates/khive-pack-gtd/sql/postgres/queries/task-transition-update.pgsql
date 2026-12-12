-- Postgres uses IS NOT DISTINCT FROM with an explicit BIGINT cast for nullable deleted_at and jsonb extraction instead of SQLite json_type/json_extract.
UPDATE {schema}.notes
SET properties = ?1,
    updated_at = ?2
WHERE id = ?3
  AND updated_at = ?4
  AND deleted_at IS NOT DISTINCT FROM ?5::bigint
  AND ?2 > updated_at
  AND (
      CASE
          WHEN properties IS NOT NULL
           AND pg_catalog.pg_input_is_valid(properties, 'jsonb')
           AND pg_catalog.jsonb_typeof(properties::jsonb) = 'object'
           AND pg_catalog.jsonb_typeof(properties::jsonb -> 'status') = 'string'
              THEN properties::jsonb ->> 'status'
          ELSE 'inbox'
      END
  ) COLLATE "C" = ?6 COLLATE "C"
  AND version = ?7
