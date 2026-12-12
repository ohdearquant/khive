-- Postgres uses jsonb extraction and pg_input_is_valid in place of SQLite json_extract/json_type.
SELECT props ->> 'to_actor' AS to_actor
FROM (
    SELECT
        id,
        created_at,
        CASE
            WHEN properties IS NOT NULL AND pg_catalog.pg_input_is_valid(properties, 'jsonb')
            THEN properties::jsonb
        END AS props
    FROM {schema}.notes
    WHERE kind = 'message'
      AND created_at >= ?1
      AND created_at <= ?2
) AS n
WHERE props IS NOT NULL
  AND pg_catalog.jsonb_typeof(props -> 'direction') = 'string'
  AND (props ->> 'direction') = 'outbound'
  AND pg_catalog.jsonb_typeof(props -> 'to_actor') = 'string'
  AND substr(props ->> 'to_actor', 1, 6) = 'email:'
ORDER BY created_at ASC, id ASC
