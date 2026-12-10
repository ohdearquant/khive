SELECT proposal_id, namespace, type_id, version, candidate_digest
FROM operation_proposals
WHERE proposal_id = ?1
