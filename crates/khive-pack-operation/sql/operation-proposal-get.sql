SELECT proposal_id, namespace, type_id, version, candidate_digest, base_version, base_digest
FROM {schema}.operation_proposals
WHERE proposal_id = ?1
