SELECT 1 AS held
FROM {schema}.operation_approvals
WHERE namespace = ?1 AND definition_id = ?2 AND version = ?3 AND part = ?4
    AND part_digest = ?5 AND actor = ?6 AND role = ?7
