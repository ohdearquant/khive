-- Postgres drops SQLite's unary '+' index-suppression hints and qualifies the store schema.
UPDATE {schema}.knowledge_atoms SET deleted_at = ?2
WHERE id IN (/* placeholders */) AND namespace = ?1 AND deleted_at IS NULL
