SELECT r.sequence, r.observed_at_us, r.payload_bytes
FROM {schema}.operation_records AS r
WHERE r.operation_id = ?1
    AND (r.kind IN ('goal', 'typing')
        OR (r.kind = 'observation' AND NOT EXISTS (SELECT 1 FROM {schema}.operation_records AS s
            WHERE s.operation_id = r.operation_id AND s.supersedes_sequence = r.sequence)))
ORDER BY r.sequence
