-- Postgres replaces SQLite json_each/typeof/json_extract/json_type/COLLATE BINARY with jsonb_array_elements_text, json/jsonb extraction, exact numeric magnitude checks, explicit nullable cursor casts, and COLLATE "C".
-- Validate each candidate once. Keep only its two source tokens in the shared result.
WITH scoped AS MATERIALIZED (
    SELECT
        id,
        namespace,
        created_at,
        updated_at,
        CASE
            WHEN properties IS NOT NULL
             AND pg_catalog.pg_input_is_valid(properties, 'jsonb')
                THEN ARRAY[properties::json -> 'status', properties::json -> 'archived_at']
        END AS sources
    FROM {schema}.notes
    WHERE kind = 'task'
      AND deleted_at IS NULL
      AND namespace IN (SELECT elem FROM pg_catalog.jsonb_array_elements_text(?1::jsonb) AS elem)
      AND (?2::text IS NULL
           OR namespace COLLATE "C" > ?2::text COLLATE "C"
           OR (namespace COLLATE "C" = ?2::text COLLATE "C"
               AND id COLLATE "C" > ?3::text COLLATE "C"))
), measurements AS (
    SELECT id, namespace, 'created_at'::text AS field, 'number'::text AS value_type, created_at::numeric AS value
    FROM scoped
    UNION ALL
    SELECT id, namespace, 'updated_at'::text, 'number'::text, updated_at::numeric
    FROM scoped
    UNION ALL
    SELECT id, namespace, 'archived_at'::text, pg_catalog.json_typeof(sources[2]),
        CASE WHEN pg_catalog.json_typeof(sources[2]) = 'number'
             THEN sources[2]::jsonb::numeric END
    FROM scoped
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
SELECT s.id, s.namespace, s.created_at, s.updated_at,
       s.sources[1]::text AS stored_status_json, s.sources[2]::text AS archived_json,
       c.created_bucket, c.updated_bucket, c.archived_bucket
FROM scoped AS s
JOIN classified AS c ON c.namespace = s.namespace AND c.id = s.id
WHERE c.created_bucket <> 'magnitude_16_digits'
   OR c.updated_bucket <> 'magnitude_16_digits'
ORDER BY s.namespace COLLATE "C", s.id COLLATE "C"
LIMIT ?4
