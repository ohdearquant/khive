-- Postgres drops SQLite's unary '+' index-suppression hint on TEXT column namespace.
SELECT id FROM {schema}.knowledge_atoms WHERE id IN (/* ids */ ?2) AND namespace = ?1 AND deleted_at IS NULL
UNION
SELECT id FROM {schema}.knowledge_domains WHERE id IN (/* ids */ ?2) AND namespace = ?1 AND deleted_at IS NULL
