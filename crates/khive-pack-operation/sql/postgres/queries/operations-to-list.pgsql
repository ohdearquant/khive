-- Postgres uses explicit casts for nullable parameters, boolean comparison for typed, and convert_from/jsonb for BYTEA JSON payloads.
SELECT o.operation_id, o.namespace, o.definition_namespace, o.definition_id,
    o.definition_version, o.definition_digest, o.parent_operation_id, o.opened_at_us
FROM {schema}.operations AS o
WHERE o.namespace = ?1
    AND (?2::bigint IS NULL OR o.opened_at_us >= ?2::bigint)
    AND (?3::bigint IS NULL OR o.opened_at_us < ?3::bigint)
    AND (?4::bigint IS NULL OR (o.definition_id IS NOT NULL OR EXISTS (SELECT 1 FROM {schema}.operation_records AS t
        WHERE t.operation_id = o.operation_id AND t.kind = 'typing')) = (?4::bigint <> 0))
    AND (?5::text IS NULL OR EXISTS (SELECT 1 FROM {schema}.operation_records AS g
        WHERE g.operation_id = o.operation_id AND g.kind = 'goal'
            AND pg_catalog.convert_from(g.payload_bytes, 'UTF8')::jsonb ->> 'goal' = ?5::text))
    AND (?6::text IS NULL OR EXISTS (SELECT 1 FROM {schema}.operation_records AS b
        WHERE b.operation_id = o.operation_id AND b.kind = 'binding'
            AND pg_catalog.convert_from(b.payload_bytes, 'UTF8')::jsonb -> 'identity' ->> 'kind' = ?6::text
            AND pg_catalog.convert_from(b.payload_bytes, 'UTF8')::jsonb -> 'identity' ->> 'key' = ?7::text
            AND NOT EXISTS (SELECT 1 FROM {schema}.operation_records AS s
                WHERE s.operation_id = b.operation_id AND s.supersedes_sequence = b.sequence)))
    AND (?8::bigint IS NULL OR o.opened_at_us > ?8::bigint OR (o.opened_at_us = ?8::bigint AND o.operation_id > ?9::text))
ORDER BY o.opened_at_us, o.operation_id
LIMIT ?10
