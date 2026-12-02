SELECT COUNT(*) AS inactive
FROM tool_grants
WHERE namespace = ?1
    AND status = 'granted'
    AND registry_id = ?2
    AND definition_digest = ?3;
