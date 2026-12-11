WITH latest AS (
    SELECT commit_order, policy_domain, namespace, run_id, view_bytes,
        row_number() OVER (
            PARTITION BY policy_domain, run_id
            ORDER BY commit_order DESC
        ) AS row_rank
    FROM {schema}.charter_waiting_changes
    WHERE policy_domain = ?1
        AND namespace IN (
            SELECT value
            FROM pg_catalog.jsonb_array_elements_text(?2::text::jsonb) AS t(value)
        )
),
selected AS MATERIALIZED (
    SELECT commit_order, view_bytes
    FROM latest
    WHERE row_rank = 1
        AND (
            (?5::bigint IS NULL AND view_bytes::jsonb ->> 'state' = 'open')
            OR (?5::bigint IS NOT NULL AND commit_order > ?5::bigint)
        )
        AND (?3::text IS NULL OR view_bytes::jsonb ->> 'charter' = ?3::text)
        AND (?4::text IS NULL OR view_bytes::jsonb -> 'subject' ->> 'kind' = ?4::text)
),
cursor AS (
    SELECT coalesce(max(commit_order), 0) AS commit_order
    FROM {schema}.charter_waiting_changes
    WHERE policy_domain = ?1
        AND namespace IN (
            SELECT value
            FROM pg_catalog.jsonb_array_elements_text(?2::text::jsonb) AS t(value)
        )
)
SELECT 0::bigint AS cursor_only, selected.view_bytes, cursor.commit_order AS cursor_order
FROM selected CROSS JOIN cursor
UNION ALL
SELECT 1::bigint AS cursor_only, NULL::text AS view_bytes, cursor.commit_order AS cursor_order
FROM cursor
WHERE NOT EXISTS (SELECT 1 FROM selected)
