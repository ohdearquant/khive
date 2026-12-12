SELECT namespace, definition_id, version, kind, digest, definition_bytes, source_bytes,
    created_at_us, effective_from_us
FROM operation_definitions
WHERE namespace = ?1 AND definition_id = ?2 AND version = ?3
