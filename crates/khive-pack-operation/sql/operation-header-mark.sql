SELECT COUNT(*) AS records, MAX(r.recorded_at_us) AS recorded_at_us
FROM operation_records AS r
WHERE r.operation_id = ?1
