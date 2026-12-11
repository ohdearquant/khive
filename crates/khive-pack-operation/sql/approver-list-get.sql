SELECT namespace, version, digest, list_bytes
FROM {schema}.operation_approver_lists
WHERE namespace = ?1 AND version = ?2
