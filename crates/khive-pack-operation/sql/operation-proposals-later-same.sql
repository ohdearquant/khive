SELECT proposal_id, set_digest
FROM {schema}.operation_proposals
WHERE namespace = ?1 AND type_id = ?2 AND base_version = ?3 AND candidate_digest = ?4
ORDER BY created_at_us, proposal_id
