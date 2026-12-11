INSERT INTO {schema}.operation_proposals
    (proposal_id, namespace, type_id, version, goal, trace, voided, candidate_digest,
     set_digest, created_at_us, base_version, base_digest)
VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
