SELECT COALESCE(MAX(sequence), 0) + 1
FROM operation_records
WHERE operation_id = ?1
