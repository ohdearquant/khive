SELECT published_by, proposal_id
FROM operation_definitions
WHERE namespace = ?1 AND definition_id = ?2 AND version = ?3 AND kind = 'operation_type'
