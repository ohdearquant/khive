SELECT COUNT(*) AS records, COALESCE(SUM(length(payload_bytes)), 0) AS payload_bytes
FROM operation_records
WHERE operation_id = ?1
