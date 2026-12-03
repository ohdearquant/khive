SELECT id, actor
FROM tool_grants
WHERE namespace = ?1
    AND status = 'revoked'
    AND decided_at = ?2
    AND decision_note = 'Registry registration retired'
    AND (
        registry_id = ?3
        OR (
            registry_id IS NULL AND definition_digest IS NULL
            AND instr(CAST(tool AS BLOB), X'2A') = 0
            AND CAST(tool AS BLOB) = CAST(?4 AS BLOB)
        )
    )
ORDER BY requested_at ASC, id ASC;
