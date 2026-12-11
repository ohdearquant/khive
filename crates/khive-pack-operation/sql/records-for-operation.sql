SELECT r.sequence AS sequence, r.kind AS kind, r.caller_key AS caller_key,
    r.payload_digest AS payload_digest, r.payload_bytes AS payload_bytes,
    r.observed_at_us AS observed_at_us, r.recorded_at_us AS recorded_at_us,
    r.supersedes_sequence AS supersedes_sequence,
    a.recorded_by AS recorded_by
FROM {schema}.operation_records r
LEFT JOIN {schema}.operation_record_actors a
    ON a.operation_id = r.operation_id AND a.sequence = r.sequence
WHERE r.operation_id = ?1
ORDER BY r.sequence
