SELECT id, actor, decision
FROM tool_policy
WHERE namespace = ?1
    AND deleted_at = ?2
    AND instr(CAST(tool AS BLOB), X'2A') = 0
    AND CAST(tool AS BLOB) = CAST(?3 AS BLOB)
ORDER BY created_at ASC, id ASC;
