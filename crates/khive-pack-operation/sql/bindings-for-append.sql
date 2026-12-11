SELECT sequence, payload_bytes
FROM {schema}.operation_records
WHERE operation_id = ?1 AND kind = 'binding'
ORDER BY sequence
