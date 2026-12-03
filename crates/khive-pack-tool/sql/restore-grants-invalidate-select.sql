SELECT id, actor
FROM tool_grants
WHERE namespace = ?1
    AND status = 'granted'
    AND registry_id IS NULL
    AND definition_digest IS NULL
    AND invalidated_by_registry_id IS NULL
    AND invalidated_at IS NULL
    AND (
        CAST(lower(tool) AS BLOB) = CAST(?2 AS BLOB)
        OR tool = '*'
        OR (
            substr(CAST(tool AS BLOB), -1) = X'2A'
            AND substr(CAST(?2 AS BLOB), 1, length(CAST(tool AS BLOB)) - 1)
                = substr(CAST(lower(tool) AS BLOB), 1, length(CAST(tool AS BLOB)) - 1)
        )
    )
ORDER BY requested_at ASC, id ASC;
