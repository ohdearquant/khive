SELECT o.operation_id
FROM operations AS o
WHERE o.namespace IN (SELECT value FROM json_each(?1))
    AND ((o.definition_namespace = ?2 AND o.definition_id = ?3)
        OR EXISTS (SELECT 1 FROM operation_records AS t
            WHERE t.operation_id = o.operation_id AND t.kind = 'typing'
                AND json_extract(CAST(t.payload_bytes AS TEXT), '$.namespace') = ?2
                AND json_extract(CAST(t.payload_bytes AS TEXT), '$.type') = ?3))
ORDER BY o.opened_at_us, o.operation_id
LIMIT ?4
