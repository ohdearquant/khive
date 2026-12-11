SELECT sequence, caller_key, payload_bytes
FROM {schema}.operation_records
WHERE operation_id = ?1 AND kind = 'typing'
ORDER BY sequence
LIMIT 2
