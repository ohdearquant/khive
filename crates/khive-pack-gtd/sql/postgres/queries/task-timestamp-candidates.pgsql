-- Postgres replaces SQLite json_each/typeof/json_extract/json_type/COLLATE BINARY with jsonb_array_elements_text, json/jsonb extraction, exact numeric magnitude checks, explicit nullable cursor casts, and COLLATE "C".
WITH scoped AS (
    SELECT
        id,
        namespace,
        created_at,
        updated_at,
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
                THEN (properties::json -> 'archived_at')::text
        END AS archived_json,
        CASE
            WHEN properties IS NOT NULL
             AND pg_catalog.pg_input_is_valid(properties, 'jsonb')
             AND pg_catalog.jsonb_typeof(properties::jsonb) = 'object'
                THEN properties::jsonb -> 'archived_at'
        END AS archived_jsonb
    FROM {schema}.notes
    WHERE kind = 'task'
      AND deleted_at IS NULL
      AND namespace IN (SELECT elem FROM pg_catalog.jsonb_array_elements_text(?1::jsonb) AS elem)
      AND (?2::text IS NULL
           OR namespace COLLATE "C" > ?2::text COLLATE "C"
           OR (namespace COLLATE "C" = ?2::text COLLATE "C"
               AND id COLLATE "C" > ?3::text COLLATE "C"))
), parsed AS (
    SELECT
        id,
        namespace,
        created_at,
        updated_at,
        stored_status_json,
        archived_json,
        pg_catalog.jsonb_typeof(archived_jsonb) AS archived_type,
        CASE
            WHEN pg_catalog.jsonb_typeof(archived_jsonb) = 'number'
                THEN archived_jsonb::numeric
        END AS archived_value
    FROM scoped
), measurements AS (
    SELECT id, namespace, 'created_at'::text AS field, 'number'::text AS value_type, created_at::numeric AS value
    FROM parsed
    UNION ALL
    SELECT id, namespace, 'updated_at'::text, 'number'::text, updated_at::numeric
    FROM parsed
    UNION ALL
    SELECT id, namespace, 'archived_at'::text, archived_type, archived_value
    FROM parsed
), bucketed AS (
    SELECT id, namespace, field,
        CASE
            WHEN value_type IS NULL OR value_type = 'null' THEN 'null'::text
            WHEN value_type <> 'number' THEN 'nonnumeric'::text
            WHEN value = 0 THEN 'epoch_zero'::text
            WHEN (value >= 1000000000 AND value < 10000000000)
              OR (value > -10000000000 AND value <= -1000000000)
                THEN 'magnitude_10_digits'::text
            WHEN (value >= 1000000000000 AND value < 10000000000000)
              OR (value > -10000000000000 AND value <= -1000000000000)
                THEN 'magnitude_13_digits'::text
            WHEN (value >= 1000000000000000 AND value < 10000000000000000)
              OR (value > -10000000000000000 AND value <= -1000000000000000)
                THEN 'magnitude_16_digits'::text
            ELSE 'other'::text
        END AS bucket
    FROM measurements
), classified AS (
    SELECT id, namespace,
        MAX(CASE WHEN field = 'created_at' THEN bucket END) AS created_bucket,
        MAX(CASE WHEN field = 'updated_at' THEN bucket END) AS updated_bucket,
        MAX(CASE WHEN field = 'archived_at' THEN bucket END) AS archived_bucket
    FROM bucketed
    GROUP BY namespace, id
)
SELECT s.id, s.namespace, s.created_at, s.updated_at, s.stored_status_json, s.archived_json,
       c.created_bucket, c.updated_bucket, c.archived_bucket
FROM parsed AS s
JOIN classified AS c ON c.namespace = s.namespace AND c.id = s.id
WHERE c.created_bucket <> 'magnitude_16_digits'
   OR c.updated_bucket <> 'magnitude_16_digits'
ORDER BY s.namespace COLLATE "C", s.id COLLATE "C"
LIMIT ?4
