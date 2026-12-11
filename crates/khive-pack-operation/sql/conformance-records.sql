SELECT r.sequence AS sequence, r.caller_key AS caller_key,
    r.payload_bytes AS payload_bytes, r.observed_at_us AS observed_at_us,
    a.recorded_by AS recorded_by
FROM {schema}.operation_records r
LEFT JOIN {schema}.operation_record_actors a
    ON a.operation_id = r.operation_id AND a.sequence = r.sequence
WHERE r.operation_id = ?1 AND r.observed_at_us <= ?2 AND r.kind <> 'typing'
ORDER BY r.observed_at_us, r.sequence
LIMIT ?3
