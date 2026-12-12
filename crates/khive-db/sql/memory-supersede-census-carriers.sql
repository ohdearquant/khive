-- ?1: one caller-readable namespace, ?2: exclusive UUID boundary or ''.
-- ?3: remaining row budget, 0..=1000. No lookahead and no property filter.
SELECT id, namespace, version,
       CASE WHEN json_valid(properties)
            THEN CASE WHEN json_type(properties, '$.supersedes') = 'text'
                      THEN json_extract(properties, '$.supersedes') END
       END AS stored_value
FROM notes INDEXED BY idx_memory_census_live
WHERE namespace = ?1 AND kind = 'memory' AND deleted_at IS NULL AND id > ?2
ORDER BY id
LIMIT CASE WHEN typeof(?3) = 'integer' AND ?3 BETWEEN 0 AND 1000 THEN ?3 ELSE 0 END;
