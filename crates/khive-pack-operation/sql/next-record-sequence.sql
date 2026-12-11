SELECT COALESCE(MAX(sequence), 0) + 1
FROM {schema}.operation_records
WHERE operation_id = ?1
