SELECT namespace
FROM notes
WHERE id = ?1 AND kind = 'memory' AND deleted_at IS NULL;
