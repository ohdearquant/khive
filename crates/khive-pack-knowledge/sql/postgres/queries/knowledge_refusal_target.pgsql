-- Postgres schema-qualified refusal target lookup excluding domain mirror rows.
SELECT a.* FROM {schema}.knowledge_atoms a
WHERE /* predicate */ AND a.deleted_at IS NULL
  AND NOT EXISTS (SELECT 1 FROM {schema}.knowledge_domains d WHERE d.id = a.id)
LIMIT 1
