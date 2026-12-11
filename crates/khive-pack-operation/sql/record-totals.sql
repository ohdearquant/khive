SELECT COUNT(*) AS records, COALESCE(SUM(length(payload_bytes)), 0) AS payload_bytes
FROM {schema}.operation_records
WHERE operation_id = ?1
