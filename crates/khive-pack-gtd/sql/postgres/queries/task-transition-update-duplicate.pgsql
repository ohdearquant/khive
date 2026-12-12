-- Postgres uses IS NOT DISTINCT FROM, jsonb extraction for status, and schema-qualified notes for both the target row and the live duplicate partner guard.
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
  AND EXISTS (
      SELECT 1
      FROM {schema}.notes AS duplicate_partner
      WHERE duplicate_partner.id = ?8
        AND duplicate_partner.kind = 'task'
        AND duplicate_partner.deleted_at IS NULL
  )
