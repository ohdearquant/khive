-- Postgres uses jsonb_array_elements_text in place of json_each and convert_from/jsonb for BYTEA JSON payloads.
SELECT o.operation_id
FROM {schema}.operations AS o
WHERE o.namespace IN (
        SELECT value
        FROM pg_catalog.jsonb_array_elements_text(?1::text::jsonb) AS t(value)
    )
    AND ((o.definition_namespace = ?2 AND o.definition_id = ?3)
        OR EXISTS (SELECT 1 FROM {schema}.operation_records AS t
            WHERE t.operation_id = o.operation_id AND t.kind = 'typing'
                AND pg_catalog.convert_from(t.payload_bytes, 'UTF8')::jsonb ->> 'namespace' = ?2
                AND pg_catalog.convert_from(t.payload_bytes, 'UTF8')::jsonb ->> 'type' = ?3))
ORDER BY o.opened_at_us, o.operation_id
LIMIT ?4
