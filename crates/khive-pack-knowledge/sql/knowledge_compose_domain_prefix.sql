SELECT id FROM {schema}.knowledge_domains
WHERE id >= ?1 AND id < ?2 AND namespace = ?3 AND deleted_at IS NULL
ORDER BY id LIMIT 2
