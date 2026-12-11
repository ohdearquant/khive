-- Postgres replaces SQLite typeof/json_valid/json_type/-> with BIGINT type constants, pg_input_is_valid, json/jsonb extraction, and SQLite-compatible type names.
SELECT id,
       namespace,
       kind,
       deleted_at,
       version,
       properties,
       created_at,
       updated_at,
       'integer'::text AS created_type,
       'integer'::text AS updated_type,
       CASE
           WHEN properties IS NULL THEN 'object'::text
           WHEN pg_catalog.pg_input_is_valid(properties, 'jsonb')
               THEN pg_catalog.jsonb_typeof(properties::jsonb)
           ELSE 'invalid'::text
       END AS properties_type,
       CASE
           WHEN properties IS NOT NULL
            AND pg_catalog.pg_input_is_valid(properties, 'jsonb')
            AND pg_catalog.jsonb_typeof(properties::jsonb) = 'object'
               THEN (properties::json -> 'status')::text
       END AS stored_status_json,
       CASE
           WHEN properties IS NOT NULL
            AND pg_catalog.pg_input_is_valid(properties, 'jsonb')
            AND pg_catalog.jsonb_typeof(properties::jsonb) = 'object'
            AND (properties::jsonb -> 'status') IS NOT NULL
               THEN CASE pg_catalog.jsonb_typeof(properties::jsonb -> 'status')
                   WHEN 'string' THEN 'text'::text
                   ELSE pg_catalog.jsonb_typeof(properties::jsonb -> 'status')
               END
       END AS stored_status_type,
       CASE
           WHEN properties IS NOT NULL
            AND pg_catalog.pg_input_is_valid(properties, 'jsonb')
            AND pg_catalog.jsonb_typeof(properties::jsonb) = 'object'
               THEN (properties::json -> 'gtd_repair')::text
       END AS repair_history_json
FROM {schema}.notes
WHERE id = ?1
LIMIT 1
