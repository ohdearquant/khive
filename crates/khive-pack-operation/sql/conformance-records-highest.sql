SELECT h.highest AS highest, p.sequence AS sequence, p.caller_key AS caller_key,
    p.payload_bytes AS payload_bytes, p.observed_at_us AS observed_at_us,
    p.recorded_by AS recorded_by
FROM (
    SELECT COALESCE(MAX(sequence), 0) AS highest
    FROM operation_records
    WHERE operation_id = ?1
) h
LEFT JOIN (
    SELECT r.sequence AS sequence, r.caller_key AS caller_key,
        r.payload_bytes AS payload_bytes, r.observed_at_us AS observed_at_us,
        a.recorded_by AS recorded_by
    FROM operation_records r
    LEFT JOIN operation_record_actors a
        ON a.operation_id = r.operation_id AND a.sequence = r.sequence
    WHERE r.operation_id = ?1 AND r.kind <> 'typing'
    ORDER BY r.observed_at_us, r.sequence
    LIMIT ?2
) p ON 1 = 1
ORDER BY p.observed_at_us, p.sequence
