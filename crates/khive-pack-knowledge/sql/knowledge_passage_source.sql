SELECT name, content, tags FROM knowledge_atoms
WHERE namespace = ?1 AND id = ?2 AND deleted_at IS NULL
