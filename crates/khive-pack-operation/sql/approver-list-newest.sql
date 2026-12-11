SELECT namespace, version, digest, list_bytes
FROM {schema}.operation_approver_lists
WHERE namespace = ?1
ORDER BY version DESC
LIMIT 1
