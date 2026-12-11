SELECT r.sequence AS sequence, r.kind AS kind, r.payload_digest AS payload_digest,
    r.payload_bytes AS payload_bytes, a.recorded_by AS recorded_by
FROM {schema}.operation_records r
LEFT JOIN {schema}.operation_record_actors a
    ON a.operation_id = r.operation_id AND a.sequence = r.sequence
WHERE r.operation_id = ?1 AND r.caller_key = ?2
