SELECT proposal_id, set_digest
FROM {schema}.operation_proposals
WHERE namespace = ?1 AND type_id = ?2 AND goal = ?3 AND trace = ?4 AND voided = ?5
    AND candidate_digest = ?6
ORDER BY created_at_us, proposal_id
