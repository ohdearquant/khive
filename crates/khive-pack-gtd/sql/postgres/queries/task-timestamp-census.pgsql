-- Postgres replaces SQLite json_each/typeof/json_extract/json_type with jsonb_array_elements_text, jsonb_typeof, and exact numeric magnitude checks.
WITH scoped AS (
    SELECT
        created_at,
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
), parsed AS (
    SELECT
        created_at,
        pg_catalog.jsonb_typeof(archived_jsonb) AS archived_type,
        CASE
            WHEN pg_catalog.jsonb_typeof(archived_jsonb) = 'number'
                THEN archived_jsonb::numeric
        END AS archived_value
    FROM scoped
), measurements AS (
    SELECT 'created_at'::text AS field, 'number'::text AS value_type, created_at::numeric AS value
    FROM parsed
    UNION ALL
    SELECT 'archived_at'::text, archived_type, archived_value
    FROM parsed
), bucketed AS (
    SELECT field,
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
)
SELECT field, bucket, COUNT(*)::bigint AS count
FROM bucketed
GROUP BY field, bucket
UNION ALL
SELECT 'comparison'::text, 'created_at_gt_archived_at_raw'::text, COUNT(*)::bigint
FROM parsed
WHERE archived_type = 'number'
  AND created_at::numeric > archived_value
