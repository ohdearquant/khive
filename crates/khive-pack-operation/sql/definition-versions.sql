SELECT namespace, definition_id, version, kind, digest, definition_bytes, source_bytes
FROM {schema}.operation_definitions
WHERE namespace = ?1 AND definition_id = ?2
ORDER BY version DESC
