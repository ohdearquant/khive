-- Postgres uses IS NOT DISTINCT FROM, jsonb extraction for status/duplicate_of, and schema-qualified notes for the live duplicate partner guard.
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
  AND properties IS NOT NULL
  AND pg_catalog.pg_input_is_valid(properties, 'jsonb')
  AND pg_catalog.jsonb_typeof(properties::jsonb) = 'object'
  AND pg_catalog.jsonb_typeof(properties::jsonb -> 'duplicate_of') = 'string'
  AND (properties::jsonb ->> 'duplicate_of') COLLATE "C" = ?6 COLLATE "C"
  AND EXISTS (
      SELECT 1
      FROM {schema}.notes AS duplicate_partner
      WHERE duplicate_partner.id = ?7
        AND duplicate_partner.kind = 'task'
        AND duplicate_partner.deleted_at IS NULL
  )
