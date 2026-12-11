-- Postgres uses explicit casts for nullable parameters, boolean comparison for typed, and convert_from/jsonb for BYTEA JSON payloads.
SELECT o.operation_id, o.opened_at_us
FROM {schema}.operations AS o
WHERE o.namespace = ?1
    AND (?2::bigint IS NULL OR (o.definition_id IS NOT NULL OR EXISTS (SELECT 1 FROM {schema}.operation_records AS t
        WHERE t.operation_id = o.operation_id AND t.kind = 'typing')) = (?2::bigint <> 0))
    AND (?3::text IS NULL OR EXISTS (SELECT 1 FROM {schema}.operation_records AS g
        WHERE g.operation_id = o.operation_id AND g.kind = 'goal'
            AND pg_catalog.convert_from(g.payload_bytes, 'UTF8')::jsonb ->> 'goal' = ?3::text))
ORDER BY o.opened_at_us, o.operation_id
LIMIT ?4
