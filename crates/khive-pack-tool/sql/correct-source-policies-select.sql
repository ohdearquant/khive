SELECT id, actor, tool, decision, note, created_at, created_by, updated_at, updated_by, history, deleted_at, deleted_by
FROM tool_policy
WHERE namespace = ?1
    AND deleted_at IS NULL
    AND decision = 'allow'
    AND instr(CAST(tool AS BLOB), X'2A') = 0
    AND CAST(lower(tool) AS BLOB) = CAST(?2 AS BLOB)
ORDER BY created_at ASC, id ASC;
