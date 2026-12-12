SELECT id, name FROM entities
WHERE kind = 'concept' AND entity_type = 'module' AND deleted_at IS NULL
