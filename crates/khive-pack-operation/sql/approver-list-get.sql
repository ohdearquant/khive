SELECT namespace, version, digest, list_bytes
FROM operation_approver_lists
WHERE namespace = ?1 AND version = ?2
