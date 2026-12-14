SELECT namespace, definition_id, version, kind, digest, definition_bytes
FROM operation_definitions
WHERE namespace = ?1 AND definition_id IN (SELECT value FROM json_each(?2))
ORDER BY definition_id, version
