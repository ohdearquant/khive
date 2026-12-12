-- Postgres uses jsonb extraction, C collation, and NULLS FIRST to match SQLite quarantine grouping and order.
SELECT
    channel_kind,
    channel_slug,
    COUNT(*) AS quarantined_count
FROM (
    SELECT
        CASE
            WHEN pg_catalog.jsonb_typeof(props -> 'channel_kind') = 'string'
            THEN (props ->> 'channel_kind') COLLATE "C"
        END AS channel_kind,
        CASE
            WHEN pg_catalog.jsonb_typeof(props -> 'channel_slug') = 'string'
            THEN (props ->> 'channel_slug') COLLATE "C"
        END AS channel_slug
    FROM (
        SELECT CASE
            WHEN properties IS NOT NULL AND pg_catalog.pg_input_is_valid(properties, 'jsonb')
            THEN properties::jsonb
        END AS props
        FROM {schema}.notes
        WHERE namespace = ?1
          AND kind = 'message'
          AND deleted_at IS NULL
    ) AS decoded
    WHERE props IS NOT NULL
      AND (props -> 'quarantined' = '"true"'::jsonb
           OR props -> 'quarantined' = 'true'::jsonb)
) AS quarantined
GROUP BY channel_kind, channel_slug
ORDER BY channel_kind NULLS FIRST, channel_slug NULLS FIRST
