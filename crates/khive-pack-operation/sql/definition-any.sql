SELECT definition_id
FROM {schema}.operation_definitions
WHERE namespace = ?1
LIMIT 1
