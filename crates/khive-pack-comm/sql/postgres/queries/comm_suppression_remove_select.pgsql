-- Postgres uses jsonb extraction with boolean-to-bigint conversion and an explicit cast for nullable ?2.
SELECT
    s.id,
    s.scope,
    s.kind,
    s.value,
    s.source,
    s.created_by,
    s.created_at,
    s.reason,
    n.id AS evidence_id,
    n.created_at AS evidence_created_at,
    p.props ->> 'direction' AS evidence_direction,
    p.props ->> 'from' AS evidence_from,
    p.props ->> 'channel_kind' AS evidence_channel_kind,
    CASE
        WHEN pg_catalog.jsonb_typeof(p.props -> 'quarantined') = 'boolean' THEN
            CASE WHEN (p.props -> 'quarantined')::boolean THEN 1::bigint ELSE 0::bigint END
        WHEN pg_catalog.jsonb_typeof(p.props -> 'quarantined') = 'number'
             AND pg_catalog.pg_input_is_valid(p.props ->> 'quarantined', 'bigint') THEN
            (p.props ->> 'quarantined')::bigint
        ELSE NULL::bigint
    END AS evidence_quarantined,
    CASE
        WHEN pg_catalog.jsonb_typeof(p.props -> 'authenticated') = 'boolean' THEN
            CASE WHEN (p.props -> 'authenticated')::boolean THEN 1::bigint ELSE 0::bigint END
        WHEN pg_catalog.jsonb_typeof(p.props -> 'authenticated') = 'number'
             AND pg_catalog.pg_input_is_valid(p.props ->> 'authenticated', 'bigint') THEN
            (p.props ->> 'authenticated')::bigint
        ELSE NULL::bigint
    END AS evidence_authenticated,
    p.props ->> 'recipient_key' AS evidence_recipient_key
FROM {schema}.comm_suppression AS s
LEFT JOIN {schema}.notes AS n
    ON n.id = ?2::text AND n.kind = 'message' AND n.deleted_at IS NULL
LEFT JOIN LATERAL (
    SELECT CASE
        WHEN n.properties IS NOT NULL AND pg_catalog.pg_input_is_valid(n.properties, 'jsonb')
        THEN n.properties::jsonb
    END AS props
) AS p ON TRUE
WHERE s.id = ?1
