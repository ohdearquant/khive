SELECT namespace, definition_id, version, kind, digest, definition_bytes
FROM operation_definitions
WHERE proposal_id = ?1 AND kind = 'operation_type'
