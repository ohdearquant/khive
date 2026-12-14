SELECT namespace, definition_id, version, kind, digest, definition_bytes, created_at_us,
    effective_from_us, published_by, proposal_id
FROM operation_definitions
WHERE namespace = ?1 AND definition_id = ?2 AND kind = 'operation_type'
ORDER BY version
