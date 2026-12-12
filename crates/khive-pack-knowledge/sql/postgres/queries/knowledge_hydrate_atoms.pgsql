-- Postgres drops SQLite's unary '+' index-suppression hint on TEXT column namespace and qualifies the store schema.
SELECT id, slug, name, content, tags, finalized, status
FROM {schema}.knowledge_atoms
WHERE id IN (/* placeholders */) AND namespace = ?1 AND deleted_at IS NULL
