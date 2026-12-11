SELECT namespace, definition_id, version, part, part_digest, actor, role, proposal_id, approved_at_us
FROM {schema}.operation_approvals
WHERE namespace = ?1 AND definition_id = ?2
ORDER BY approved_at_us, version, part, actor, role
