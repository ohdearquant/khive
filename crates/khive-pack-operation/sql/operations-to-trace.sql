SELECT o.operation_id, o.opened_at_us
FROM operations AS o
WHERE o.namespace = ?1
    AND (?2 IS NULL OR (o.definition_id IS NOT NULL OR EXISTS (SELECT 1 FROM operation_records AS t
        WHERE t.operation_id = o.operation_id AND t.kind = 'typing')) = ?2)
    AND (?3 IS NULL OR EXISTS (SELECT 1 FROM operation_records AS g
        WHERE g.operation_id = o.operation_id AND g.kind = 'goal'
            AND json_extract(CAST(g.payload_bytes AS TEXT), '$.goal') = ?3))
    AND (?4 IS NULL OR EXISTS (SELECT 1 FROM operation_records AS b
        WHERE b.operation_id = o.operation_id AND b.kind = 'binding'
            AND json_extract(CAST(b.payload_bytes AS TEXT), '$.identity.kind') = ?4
            AND json_extract(CAST(b.payload_bytes AS TEXT), '$.identity.key') = ?5
            AND NOT EXISTS (SELECT 1 FROM operation_records AS s
                WHERE s.operation_id = b.operation_id AND s.supersedes_sequence = b.sequence)))
ORDER BY o.opened_at_us, o.operation_id
LIMIT ?6
