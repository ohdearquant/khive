UPDATE tool_grants
SET invalidated_by_registry_id = ?1, invalidated_at = ?2
WHERE namespace = ?3
    AND status = 'granted'
    AND registry_id IS NULL
    AND definition_digest IS NULL
    AND invalidated_by_registry_id IS NULL
    AND invalidated_at IS NULL
    AND (
        CAST(lower(tool) AS BLOB) = CAST(?4 AS BLOB)
        OR tool = '*'
        OR (
            substr(CAST(tool AS BLOB), -1) = X'2A'
            AND substr(CAST(?4 AS BLOB), 1, length(CAST(tool AS BLOB)) - 1)
                = substr(CAST(lower(tool) AS BLOB), 1, length(CAST(tool AS BLOB)) - 1)
        )
    )
    AND (?5 IS NULL OR id IN (SELECT value FROM json_each(?5)));
