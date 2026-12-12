-- Postgres drops SQLite's unary '+' index-suppression hint on TEXT column namespace and qualifies the store schema.
SELECT id, slug, name, description, tags, status
FROM {schema}.knowledge_domains
WHERE id IN (/* placeholders */) AND namespace = ?1 AND deleted_at IS NULL
