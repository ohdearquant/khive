SELECT namespace, list, version, digest, list_bytes
FROM {schema}.operation_namespace_lists
WHERE namespace = ?1 AND list = ?2 AND version = ?3
