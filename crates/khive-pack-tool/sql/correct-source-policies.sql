UPDATE tool_policy
SET deleted_at = ?1, deleted_by = ?2
WHERE namespace = ?3
    AND deleted_at IS NULL
    AND decision = 'allow'
    AND instr(CAST(tool AS BLOB), X'2A') = 0
    AND CAST(lower(tool) AS BLOB) = CAST(?4 AS BLOB)
    AND (?5 IS NULL OR id IN (SELECT value FROM json_each(?5)));
