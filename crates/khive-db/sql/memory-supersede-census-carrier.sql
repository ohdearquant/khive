SELECT id, namespace, version,
       CASE WHEN json_valid(properties)
            THEN CASE WHEN json_type(properties, '$.supersedes') = 'text'
                      THEN json_extract(properties, '$.supersedes') END
       END AS stored_value
FROM notes
WHERE id = ?1 AND namespace = ?2 AND kind = 'memory' AND deleted_at IS NULL
LIMIT 1;
